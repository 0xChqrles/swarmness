//! `[3] Decisions` — Owner Decision Studio:
//! - Sub-tab 1: **Proposals** (waiting strategist proposals, cited IDs, method-free badge, `a` Accept / `x` Reject w/ inline reason)
//! - Sub-tab 2: **Approvals** (staged actions & releases, guard badges, `a` Approve / `x` Decline)
//! - Sub-tab 3: **Blind A/B Rate (`hx rate`)** (side-by-side `Candidate A (Left)` vs `Candidate B (Right)` with ZERO lineage/model labels, `1`/`←`, `2`/`→`, `=`, `s` + live owner weekly budget meter)

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;
use serde_json::Value;

use crate::app::{App, ClickTarget, DecisionTab, InputMode};
use crate::data::{format_route_proposal_summary, PendingApproval};
use crate::theme::{
    accent_card_block, card_block, header_style, muted_style, pill, precision_bar_spans,
    secondary_style, selected_style, soft_pill, state_pill, styled_citation_spans, tail_window,
    truncate_ellipsis, ACCENT_CYAN, BG_CANVAS, BG_CARD, SEM_AMBER, SEM_CRIMSON, SEM_EMERALD,
    SEM_GOLD, SEM_VIOLET, TEXT_PRIMARY, TEXT_SECONDARY,
};

pub fn render(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let min_body = if area.height < 12 { 2 } else { 6 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(min_body)])
        .split(area);

    render_subtabs(frame, app, chunks[0]);

    match app.decision_tab {
        DecisionTab::Proposals => render_proposals(frame, app, chunks[1]),
        DecisionTab::Approvals => render_approvals(frame, app, chunks[1]),
        DecisionTab::BlindRate => render_blind_rate(frame, app, chunks[1]),
    }
}

fn render_subtabs(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;

    for tab in DecisionTab::ALL {
        let count = match tab {
            DecisionTab::Proposals => app.snapshot.waiting_proposals.len(),
            DecisionTab::Approvals => app.snapshot.approvals.len(),
            DecisionTab::BlindRate => app.snapshot.blind_pairs.len(),
        };
        let label = format!(" {} ({count}) ", tab.label());
        let w = label.chars().count() as u16;
        let rect = Rect::new(
            x,
            area.y,
            w.min(area.x.saturating_add(area.width).saturating_sub(x)),
            1,
        );
        if rect.width > 0 {
            app.hitboxes.push((rect, ClickTarget::DecisionSubTab(tab)));
        }
        x = x.saturating_add(w + 1);

        let style = if app.decision_tab == tab {
            Style::default()
                .bg(SEM_VIOLET)
                .fg(BG_CANVAS)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(BG_CARD).fg(TEXT_SECONDARY)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }

    spans.push(Span::styled("  h/l Switch Sub-tab", muted_style()));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_proposals(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let reject_prompt_height = matches!(app.input_mode, InputMode::ProposalRejectReason { .. })
        .then_some(3)
        .unwrap_or(0);
    let min_list = if area.height < 14 { 2 } else { 6 };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(min_list),
            Constraint::Length(reject_prompt_height),
        ])
        .split(area);

    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
        .split(rows[0]);

    // Left: Waiting proposals list
    let list_block = card_block(
        Line::from(vec![Span::styled(
            format!(
                " WAITING PROPOSALS ({}) ",
                app.snapshot.waiting_proposals.len()
            ),
            Style::default().fg(SEM_VIOLET).add_modifier(Modifier::BOLD),
        )]),
        true,
        app.anim.flash_intensity("proposals"),
    );
    let list_inner = list_block.inner(split[0]);
    frame.render_widget(list_block, split[0]);

    if app.snapshot.waiting_proposals.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No strategist proposals awaiting owner confirmation.",
                muted_style(),
            ))),
            list_inner,
        );
    } else {
        let visible = list_inner.height.max(1) as usize;
        let total = app.snapshot.waiting_proposals.len();
        let start = app
            .proposal_idx
            .saturating_sub(visible / 2)
            .min(total.saturating_sub(visible));
        let mut lines = Vec::new();
        let mut y = list_inner.y;
        for (rel_idx, p) in app
            .snapshot
            .waiting_proposals
            .iter()
            .skip(start)
            .take(visible)
            .enumerate()
        {
            let abs_idx = start + rel_idx;
            let is_sel = abs_idx == app.proposal_idx;
            let prefix = if is_sel { "▸ " } else { "  " };
            let is_route = p.action == "route";
            let preview_owned = if is_route {
                format_route_proposal_summary(&p.payload)
            } else {
                p.payload
                    .get("statement")
                    .and_then(Value::as_str)
                    .or(p.question.as_deref())
                    .unwrap_or("")
                    .to_string()
            };
            let action_badge = if is_route {
                pill("ROUTE", ACCENT_CYAN)
            } else {
                soft_pill(p.action.to_uppercase(), SEM_VIOLET)
            };
            let w = list_inner.width.saturating_sub(18).max(8) as usize;
            lines.push(Line::from(vec![
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(if is_sel { ACCENT_CYAN } else { TEXT_SECONDARY })
                        .add_modifier(Modifier::BOLD),
                ),
                action_badge,
                Span::styled(format!(" {} ", p.id), Style::default().fg(ACCENT_CYAN)),
                Span::styled(
                    truncate_ellipsis(&preview_owned, w),
                    if is_sel {
                        selected_style()
                    } else {
                        Style::default().fg(TEXT_PRIMARY)
                    },
                ),
            ]));
            if y < list_inner.y + list_inner.height {
                app.hitboxes.push((
                    Rect::new(list_inner.x, y, list_inner.width, 1),
                    ClickTarget::ProposalRow(abs_idx),
                ));
                y += 1;
            }
        }
        frame.render_widget(Paragraph::new(lines), list_inner);
    }

    // Right: Selected proposal detail
    let det_block = card_block(
        Line::from(vec![
            Span::styled(
                " PROPOSAL INSPECTOR ",
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            pill("METHOD-FREE D61", SEM_EMERALD),
            Span::raw(" "),
        ]),
        false,
        app.anim.flash_intensity("proposals"),
    );
    let det_inner = det_block.inner(split[1]);
    frame.render_widget(det_block, split[1]);

    if let Some(p) = app.snapshot.waiting_proposals.get(app.proposal_idx) {
        let sources: Vec<String> = p
            .payload
            .get("sources")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|id| format!("[{id}]"))
                    .collect()
            })
            .unwrap_or_default();
        let src_line = if sources.is_empty() {
            "none".to_string()
        } else {
            sources.join(" ")
        };

        let lines = if p.action == "route" {
            let summary = format_route_proposal_summary(&p.payload);
            let qkind = p
                .payload
                .get("question_kind")
                .and_then(Value::as_str)
                .unwrap_or("*");
            let tag = p.payload.get("tag").and_then(Value::as_str);
            let fallback = p
                .payload
                .get("fallback")
                .and_then(Value::as_str)
                .unwrap_or("auto");
            let note = p
                .payload
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("Smart routing override proposal");
            let fb_color = if fallback == "wait" {
                SEM_AMBER
            } else {
                SEM_EMERALD
            };
            let mut rlines = vec![
                Line::from(vec![
                    Span::styled(" ID: ", muted_style()),
                    Span::styled(
                        p.id.clone(),
                        Style::default()
                            .fg(ACCENT_CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("   Goal: ", muted_style()),
                    Span::styled(p.goal.clone(), Style::default().fg(TEXT_PRIMARY)),
                    Span::raw("   "),
                    pill("ROUTE", ACCENT_CYAN),
                ]),
                Line::from(vec![
                    Span::styled(" Rule: ", muted_style()),
                    Span::styled(
                        summary,
                        Style::default()
                            .fg(ACCENT_CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(" Task Kind: ", muted_style()),
                    Span::styled(qkind.to_string(), Style::default().fg(TEXT_PRIMARY)),
                    Span::styled("   Fallback: ", muted_style()),
                    soft_pill(fallback.to_uppercase(), fb_color),
                ]),
            ];
            if let Some(t) = tag {
                rlines.push(Line::from(vec![
                    Span::styled(" Tag: ", muted_style()),
                    Span::styled(t.to_string(), Style::default().fg(SEM_GOLD)),
                ]));
            }
            rlines.push(Line::from(styled_citation_spans(
                &format!(" Cited Records: {src_line}"),
                secondary_style(),
            )));
            rlines.push(Line::from(""));
            rlines.push(Line::from(Span::styled(
                format!(" {note}"),
                Style::default().fg(TEXT_PRIMARY),
            )));
            rlines.push(Line::from(Span::styled(
                " Unsteered exploratory lane remains exempt (D62).",
                muted_style(),
            )));
            rlines.push(Line::from(""));
            rlines.push(Line::from(vec![
                Span::raw(" "),
                pill("a", SEM_EMERALD),
                Span::styled(" Accept Routing Rule   ", Style::default().fg(SEM_EMERALD)),
                pill("x", SEM_CRIMSON),
                Span::styled(" Reject w/ Reason", Style::default().fg(SEM_CRIMSON)),
            ]));
            rlines
        } else {
            let kind = p
                .payload
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or(&p.action);
            let stmt = p
                .payload
                .get("statement")
                .and_then(Value::as_str)
                .unwrap_or("(target action)");
            let cost = p
                .payload
                .get("card_allowance")
                .and_then(Value::as_i64)
                .map(|c| format!("{c} cards max"))
                .unwrap_or_else(|| "0 cards (queue edit)".to_string());

            let mut qlines = vec![
                Line::from(vec![
                    Span::styled(" ID: ", muted_style()),
                    Span::styled(
                        p.id.clone(),
                        Style::default()
                            .fg(ACCENT_CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("   Goal: ", muted_style()),
                    Span::styled(p.goal.clone(), Style::default().fg(TEXT_PRIMARY)),
                    Span::styled("   Kind: ", muted_style()),
                    soft_pill(kind.to_uppercase(), SEM_VIOLET),
                ]),
                Line::from(vec![
                    Span::styled(" Cost: ", muted_style()),
                    Span::styled(cost, Style::default().fg(SEM_GOLD)),
                    Span::styled("   Class: ", muted_style()),
                    Span::styled(
                        p.payload
                            .get("class")
                            .and_then(Value::as_str)
                            .unwrap_or("private")
                            .to_string(),
                        secondary_style(),
                    ),
                ]),
                Line::from(styled_citation_spans(
                    &format!(" Cited Records: {src_line}"),
                    secondary_style(),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    " Target Statement (zero method prose):",
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(styled_citation_spans(
                    &format!(" {stmt}"),
                    Style::default().fg(TEXT_PRIMARY),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::raw(" "),
                    pill("a", SEM_EMERALD),
                    Span::styled(" Accept as Owner   ", Style::default().fg(SEM_EMERALD)),
                    pill("x", SEM_CRIMSON),
                    Span::styled(" Reject w/ Reason", Style::default().fg(SEM_CRIMSON)),
                ]),
            ];
            if let Some(ref tq) = p.question {
                qlines.insert(
                    2,
                    Line::from(vec![
                        Span::styled(" Target Question: ", muted_style()),
                        Span::styled(tq.clone(), Style::default().fg(ACCENT_CYAN)),
                    ]),
                );
            }
            qlines
        };
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), det_inner);
    }

    // Optional inline rejection reason input bar
    if let InputMode::ProposalRejectReason { proposal_id, input } = &app.input_mode {
        let box_block = accent_card_block(
            Line::from(vec![Span::styled(
                format!(" REJECT {proposal_id} — Enter Reason (Enter to confirm, Esc to cancel) "),
                Style::default()
                    .fg(SEM_CRIMSON)
                    .add_modifier(Modifier::BOLD),
            )]),
            SEM_CRIMSON,
        );
        let max_input = rows[1].width.saturating_sub(14) as usize;
        let visible_input = tail_window(input, max_input);
        let prompt = Line::from(vec![
            Span::styled(" Reason: ", Style::default().fg(SEM_CRIMSON)),
            Span::styled(visible_input, Style::default().fg(TEXT_PRIMARY)),
            Span::styled("█", Style::default().fg(SEM_CRIMSON)),
        ]);
        frame.render_widget(Paragraph::new(prompt).block(box_block), rows[1]);
    }
}

fn render_approvals(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
        .split(area);

    let list_block = card_block(
        Line::from(vec![Span::styled(
            format!(" PENDING APPROVALS ({}) ", app.snapshot.approvals.len()),
            Style::default().fg(SEM_AMBER).add_modifier(Modifier::BOLD),
        )]),
        true,
        app.anim.flash_intensity("approvals"),
    );
    let list_inner = list_block.inner(split[0]);
    frame.render_widget(list_block, split[0]);

    if app.snapshot.approvals.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No staged actions or releases waiting for approval.",
                muted_style(),
            ))),
            list_inner,
        );
    } else {
        let visible = list_inner.height.max(1) as usize;
        let total = app.snapshot.approvals.len();
        let start = app
            .approval_idx
            .saturating_sub(visible / 2)
            .min(total.saturating_sub(visible));
        let detail_w = list_inner.width.saturating_sub(18).max(6) as usize;
        let mut lines = Vec::new();
        let mut y = list_inner.y;
        for (rel_idx, item) in app
            .snapshot
            .approvals
            .iter()
            .skip(start)
            .take(visible)
            .enumerate()
        {
            let abs_idx = start + rel_idx;
            let is_sel = abs_idx == app.approval_idx;
            let prefix = if is_sel { "▸ " } else { "  " };
            let detail = match item {
                PendingApproval::Action(a) => {
                    format!("{} [{}]", a.action_type, a.mode.as_str())
                }
                PendingApproval::Release(r) => {
                    format!("release P={:.0}%", r.chance.unwrap_or(0.0) * 100.0)
                }
            };
            lines.push(Line::from(vec![
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(if is_sel { ACCENT_CYAN } else { TEXT_SECONDARY })
                        .add_modifier(Modifier::BOLD),
                ),
                state_pill(item.state_label()),
                Span::styled(format!(" {} ", item.id()), Style::default().fg(ACCENT_CYAN)),
                Span::styled(
                    truncate_ellipsis(&detail, detail_w),
                    if is_sel {
                        selected_style()
                    } else {
                        Style::default().fg(TEXT_PRIMARY)
                    },
                ),
            ]));
            if y < list_inner.y + list_inner.height {
                app.hitboxes.push((
                    Rect::new(list_inner.x, y, list_inner.width, 1),
                    ClickTarget::ApprovalRow(abs_idx),
                ));
                y += 1;
            }
        }
        frame.render_widget(Paragraph::new(lines), list_inner);
    }

    let det_block = card_block(
        Line::from(vec![Span::styled(
            " GUARD & BLAST-RADIUS INSPECTOR ",
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        )]),
        false,
        app.anim.flash_intensity("approvals"),
    );
    let det_inner = det_block.inner(split[1]);
    frame.render_widget(det_block, split[1]);

    if let Some(item) = app.snapshot.approvals.get(app.approval_idx) {
        let lines = match item {
            PendingApproval::Action(a) => vec![
                Line::from(vec![
                    Span::styled(" Action ID: ", muted_style()),
                    Span::styled(
                        a.id.clone(),
                        Style::default()
                            .fg(ACCENT_CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    state_pill(a.state.as_str()),
                ]),
                Line::from(vec![
                    Span::styled(" Guards:    ", muted_style()),
                    pill(a.mode.as_str().to_uppercase(), SEM_EMERALD),
                    Span::raw(" "),
                    soft_pill("BLAST: 1 ITEM", SEM_AMBER),
                    Span::raw(" "),
                    if a.canary {
                        pill("CANARY", SEM_CRIMSON)
                    } else {
                        soft_pill("CANARY: CLEAN", SEM_EMERALD)
                    },
                ]),
                Line::from(vec![
                    Span::styled(" Type:      ", muted_style()),
                    Span::styled(a.action_type.clone(), Style::default().fg(TEXT_PRIMARY)),
                ]),
                Line::from(vec![
                    Span::styled(" Payload:   ", muted_style()),
                    Span::styled(truncate_ellipsis(&a.payload, 28), secondary_style()),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::raw(" "),
                    pill("a", SEM_EMERALD),
                    Span::styled(" Approve (+24h)   ", Style::default().fg(SEM_EMERALD)),
                    pill("x", SEM_CRIMSON),
                    Span::styled(" Decline / Revoke", Style::default().fg(SEM_CRIMSON)),
                ]),
            ],
            PendingApproval::Release(r) => {
                let export_badge = if r
                    .export_report_hash
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    pill("EXPORT VERIFIED", SEM_EMERALD)
                } else {
                    pill("NO EXPORT REPORT", SEM_CRIMSON)
                };
                vec![
                    Line::from(vec![
                        Span::styled(" Release: ", muted_style()),
                        Span::styled(
                            r.id.clone(),
                            Style::default()
                                .fg(ACCENT_CYAN)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("  "),
                        state_pill(r.state.as_str()),
                    ]),
                    Line::from(vec![
                        Span::styled(" Guards:  ", muted_style()),
                        export_badge,
                        Span::raw(" "),
                        soft_pill("PER-TREE HASH LOCK", SEM_VIOLET),
                    ]),
                    Line::from(vec![
                        Span::styled(" Tree:    ", muted_style()),
                        Span::styled(truncate_ellipsis(&r.tree, 32), secondary_style()),
                    ]),
                    Line::from(vec![
                        Span::styled(" P(now):  ", muted_style()),
                        Span::styled(
                            format!("{:.1}%", r.chance.unwrap_or(0.0) * 100.0),
                            Style::default()
                                .fg(SEM_EMERALD)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(""),
                    Line::from(vec![
                        Span::raw(" "),
                        pill("a", SEM_EMERALD),
                        Span::styled(" Approve Tree (+24h)   ", Style::default().fg(SEM_EMERALD)),
                        pill("x", SEM_CRIMSON),
                        Span::styled(" Decline / Revoke", Style::default().fg(SEM_CRIMSON)),
                    ]),
                ]
            }
        };
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), det_inner);
    }
}

fn render_blind_rate(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let min_cards = if area.height < 12 { 2 } else { 6 };
    let vote_h = if area.height < 10 { 1 } else { 2 };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),      // Rating Budget & Blind Shield Bar
            Constraint::Min(min_cards), // Side-by-side Candidate A (Left) vs Candidate B (Right)
            Constraint::Length(vote_h), // Vote Controls
        ])
        .split(area);

    // Top: Owner weekly rating budget meter + blind shield badge
    let budget_block = accent_card_block(
        Line::from(vec![
            Span::raw(" "),
            pill("BLIND A/B RATING (D51)", ACCENT_CYAN),
            Span::raw(" "),
            soft_pill("ZERO LINEAGE / MODEL LABELS", SEM_EMERALD),
            Span::raw(" "),
        ]),
        ACCENT_CYAN,
    );
    let budget_inner = budget_block.inner(rows[0]);
    frame.render_widget(budget_block, rows[0]);

    let ratio = app.anim.spring_value("rating_budget", 0.0);
    let bar_w = budget_inner.width.saturating_sub(36).clamp(8, 28) as usize;
    let mut b_spans = vec![Span::styled(" Weekly Owner Budget: ", secondary_style())];
    b_spans.extend(precision_bar_spans(
        ratio,
        bar_w,
        if ratio > 0.85 { SEM_AMBER } else { SEM_EMERALD },
        None,
        SEM_GOLD,
    ));
    b_spans.push(Span::styled(
        format!(
            " {:.1}/{:.0} min  ({} pairs left)",
            app.snapshot.owner_rating_minutes_used,
            app.snapshot.owner_rating_minutes_budget,
            app.snapshot.blind_pairs.len()
        ),
        Style::default().fg(TEXT_PRIMARY),
    ));
    frame.render_widget(Paragraph::new(Line::from(b_spans)), budget_inner);

    // Middle: Side-by-side blind cards — STRICTLY NEVER renders lineage, model, family, or source!
    let flash = app.anim.flash_intensity("blind_rate");
    if let Some(pair) = app.current_blind_pair().cloned() {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[1]);

        let left_block = card_block(
            Line::from(vec![
                Span::raw(" "),
                pill("1 / ←", ACCENT_CYAN),
                Span::styled(
                    " Candidate A (Left) ",
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            true,
            flash,
        );
        let right_block = card_block(
            Line::from(vec![
                Span::raw(" "),
                pill("2 / →", SEM_VIOLET),
                Span::styled(
                    " Candidate B (Right) ",
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            true,
            flash,
        );

        let card_inner_w = cols[0].width.saturating_sub(2).max(1) as usize;
        let card_inner_h = cols[0].height.saturating_sub(2).max(1) as usize;
        let est_lines = |txt: &str| -> usize {
            txt.lines()
                .map(|l| l.chars().count().div_ceil(card_inner_w).max(1))
                .sum()
        };
        let max_content_lines = est_lines(&pair.left_text).max(est_lines(&pair.right_text));
        app.blind_card_max_scroll = max_content_lines
            .saturating_sub(card_inner_h)
            .min(u16::MAX as usize) as u16;
        app.blind_card_scroll = app.blind_card_scroll.min(app.blind_card_max_scroll);

        frame.render_widget(
            Paragraph::new(pair.left_text)
                .block(left_block)
                .scroll((app.blind_card_scroll, 0))
                .wrap(Wrap { trim: false }),
            cols[0],
        );
        frame.render_widget(
            Paragraph::new(pair.right_text)
                .block(right_block)
                .scroll((app.blind_card_scroll, 0))
                .wrap(Wrap { trim: false }),
            cols[1],
        );
    } else {
        app.blind_card_max_scroll = 0;
        app.blind_card_scroll = 0;
        let done_block = accent_card_block(
            Line::from(vec![
                Span::raw(" "),
                pill("ALL RATED", SEM_EMERALD),
                Span::raw(" "),
            ]),
            SEM_EMERALD,
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " All blind anchor pairs in the active set have been rated by the owner.",
                Style::default().fg(SEM_EMERALD),
            )))
            .block(done_block),
            rows[1],
        );
    }

    // Bottom: Crisp voting controls strip
    let vote_line = Line::from(vec![
        Span::raw(" Vote:  "),
        pill("1 / ←", ACCENT_CYAN),
        Span::styled(" Prefer Left   ", Style::default().fg(TEXT_PRIMARY)),
        pill("2 / →", SEM_VIOLET),
        Span::styled(" Prefer Right   ", Style::default().fg(TEXT_PRIMARY)),
        pill("=", SEM_GOLD),
        Span::styled(" Tie   ", Style::default().fg(TEXT_PRIMARY)),
        soft_pill("s", TEXT_SECONDARY),
        Span::styled(" Skip Pair", secondary_style()),
    ]);
    frame.render_widget(Paragraph::new(vote_line).style(header_style()), rows[2]);
}
