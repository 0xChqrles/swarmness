//! `[2] Feed` — Chronological Read-Only Team Stream (`hx feed`, D63):
//! - Interactive filter chips (`All`, `Outcomes`, `Verdicts`, `Surprises`, `Proposals`, `Promotions`)
//! - Embargo shield indicator strictly honoring `build_team_feed` hiding
//! - Split detail inspector with record IDs & `[d]` shortcut to jump directly into 1-on-1 Leg Debrief

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{item_has_surprise, App, ClickTarget, FeedFilter};
use crate::theme::{
    card_block, muted_style, pill, secondary_style, selected_style, soft_pill,
    styled_citation_spans, truncate_ellipsis, ACCENT_CYAN, BG_CANVAS, BG_CARD, SEM_AMBER,
    SEM_EMERALD, SEM_GOLD, SEM_VIOLET, TEXT_PRIMARY, TEXT_SECONDARY,
};

pub fn render(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let min_body = if area.height < 12 { 2 } else { 6 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(min_body)])
        .split(area);

    render_filter_chips(frame, app, chunks[0]);

    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(56), Constraint::Percentage(44)])
        .split(chunks[1]);

    render_feed_list(frame, app, split[0]);
    render_feed_inspector(frame, app, split[1]);
}

fn render_filter_chips(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let compact = area.width < 95;
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;

    for chip in FeedFilter::ALL {
        let name = if compact {
            match chip {
                FeedFilter::All => "All",
                FeedFilter::Outcomes => "Out",
                FeedFilter::Verdicts => "Verd",
                FeedFilter::Surprises => "Surp",
                FeedFilter::Proposals => "Prop",
                FeedFilter::Promotions => "Prom",
            }
        } else {
            chip.label()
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
            app.hitboxes.push((rect, ClickTarget::FeedChip(chip)));
        }
        x = x.saturating_add(w + 1);

        let style = if app.feed_filter == chip {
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

    let withheld = app.snapshot.team_feed.withheld_embargoed;
    if withheld > 0 {
        let shield = if compact {
            format!("EMB:{withheld} HIDDEN")
        } else {
            format!("EMBARGO SHIELD: {withheld} WITHHELD")
        };
        spans.push(pill(shield, SEM_GOLD));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_feed_list(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let items: Vec<_> = app.filtered_feed_items().into_iter().cloned().collect();
    let block = card_block(
        Line::from(vec![
            Span::styled(
                format!(" CHRONOLOGICAL STREAM ({}) ", items.len()),
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("read-only ledger view ", muted_style()),
        ]),
        true,
        0.0,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No items match the active filter.",
                muted_style(),
            ))),
            inner,
        );
        return;
    }

    let visible = inner.height.max(1) as usize;
    let start = app.feed_idx.saturating_sub(visible / 2);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut y = inner.y;

    for (rel_idx, item) in items.iter().skip(start).take(visible).enumerate() {
        let abs_idx = start + rel_idx;
        let is_sel = abs_idx == app.feed_idx;
        let is_surprise = item_has_surprise(item);

        let badge = if is_surprise {
            pill("SURPRISE", SEM_GOLD)
        } else {
            match item.kind.as_str() {
                "verdict" => soft_pill("VERDICT", SEM_EMERALD),
                "base_promoted" => pill("PROMOTED", SEM_EMERALD),
                "proposal_waiting" => soft_pill("PROPOSAL", SEM_VIOLET),
                "leg_outcome" => soft_pill("OUTCOME", ACCENT_CYAN),
                "card" => soft_pill("CARD", SEM_AMBER),
                "closure" => soft_pill("CLOSURE", SEM_AMBER),
                other => soft_pill(other.to_uppercase(), TEXT_SECONDARY),
            }
        };

        let prefix = if is_sel { "▸ " } else { "  " };
        let summary_w = inner.width.saturating_sub(22).max(8) as usize;
        let text_style = if is_sel {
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
            badge,
            Span::styled(
                format!(" {:<4} ", item.record_id),
                Style::default().fg(ACCENT_CYAN),
            ),
            Span::styled(truncate_ellipsis(&item.summary, summary_w), text_style),
        ]));

        if y < inner.y + inner.height {
            app.hitboxes.push((
                Rect::new(inner.x, y, inner.width, 1),
                ClickTarget::FeedRow(abs_idx),
            ));
            y += 1;
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_feed_inspector(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let block = card_block(
        Line::from(vec![Span::styled(
            " RECORD INSPECTOR ",
            Style::default().fg(SEM_VIOLET).add_modifier(Modifier::BOLD),
        )]),
        false,
        0.0,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let items = app.filtered_feed_items();
    let Some(item) = items.get(app.feed_idx) else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " Select an item to inspect its ledger details.",
                muted_style(),
            ))),
            inner,
        );
        return;
    };

    let mut lines: Vec<Line<'static>> = vec![
        Line::from(vec![
            Span::styled(" Record ID: ", muted_style()),
            Span::styled(
                item.record_id.clone(),
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   Kind: ", muted_style()),
            soft_pill(item.kind.to_uppercase(), SEM_VIOLET),
        ]),
        Line::from(vec![
            Span::styled(" Timestamp: ", muted_style()),
            Span::styled(item.ts.clone(), secondary_style()),
        ]),
    ];
    if let Some(ref gid) = item.goal_id {
        lines.push(Line::from(vec![
            Span::styled(" Goal:      ", muted_style()),
            Span::styled(gid.clone(), Style::default().fg(TEXT_PRIMARY)),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Summary:",
        Style::default()
            .fg(TEXT_PRIMARY)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(styled_citation_spans(
        &format!(" {}", item.summary),
        Style::default().fg(TEXT_PRIMARY),
    )));

    // Highlight surprises in Luminous Gold.
    if let Some(surprises) = item.details.get("surprises").and_then(|v| v.as_array()) {
        if !surprises.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::raw(" "),
                pill("UNSTEERED SURPRISE", SEM_GOLD),
            ]));
            for s in surprises {
                if let Some(txt) = s.as_str() {
                    lines.push(Line::from(Span::styled(
                        format!("  ★ {txt}"),
                        Style::default().fg(SEM_GOLD),
                    )));
                }
            }
        }
    }

    // Structured detail fields.
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Structured Telemetry:",
        Style::default()
            .fg(TEXT_SECONDARY)
            .add_modifier(Modifier::BOLD),
    )));
    if let Some(obj) = item.details.as_object() {
        for (k, v) in obj {
            if v.is_null() || k == "surprises" {
                continue;
            }
            let rendered = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Array(a) if a.is_empty() => continue,
                other => other.to_string(),
            };
            lines.push(Line::from(vec![
                Span::styled(format!("  {k}: "), muted_style()),
                Span::styled(
                    truncate_ellipsis(
                        &rendered,
                        inner
                            .width
                            .saturating_sub((k.len() as u16).saturating_add(6))
                            as usize,
                    ),
                    Style::default().fg(TEXT_PRIMARY),
                ),
            ]));
        }
    }

    if item.kind == "leg_outcome" {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw(" "),
            pill("d", ACCENT_CYAN),
            Span::styled(
                format!(" Open 1-on-1 Isolated Debrief for {}", item.record_id),
                Style::default().fg(ACCENT_CYAN),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}
