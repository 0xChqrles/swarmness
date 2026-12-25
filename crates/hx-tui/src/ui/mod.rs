//! Top-level Precision Mission Control UI renderer: Telemetry Strip, Navigation Tabs,
//! View Router, Onboarding Screen, Footer Bar, Sliding Toasts, and Modal Overlays.

pub mod cockpit;
pub mod decisions;
pub mod feed;
pub mod legs;
pub mod strategist;
pub mod system;

use chrono::{DateTime, Duration, Utc};
use hx_bench::morning::format_duration_short;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{App, ClickTarget, InputMode, ViewId};
use crate::theme::{
    accent_card_block, canvas_style, centered_rect, header_style, muted_style, pill,
    secondary_style, selected_style, soft_pill, tail_window, truncate_ellipsis, ACCENT_CYAN,
    BG_CANVAS, BG_CARD, BG_HEADER, BORDER_DIM, SEM_AMBER, SEM_CRIMSON, SEM_EMERALD, SEM_GOLD,
    SEM_VIOLET, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};

/// Renders one complete Mission Control frame and updates mouse click hitboxes.
pub fn render(frame: &mut Frame<'_>, app: &mut App) {
    app.hitboxes.clear();
    let area = frame.area();
    frame.render_widget(Block::default().style(canvas_style()), area);

    let main_min = if area.height < 16 { 4 } else { 8 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),     // Telemetry Strip
            Constraint::Length(1),     // Nav Tabs
            Constraint::Min(main_min), // Active View
            Constraint::Length(1),     // Footer Keybind Strip
        ])
        .split(area);

    render_telemetry_strip(frame, app, chunks[0]);
    render_nav_bar(frame, app, chunks[1]);

    if !app.snapshot.initialized {
        render_onboarding(frame, app, chunks[2]);
    } else {
        match app.view {
            ViewId::Cockpit => cockpit::render(frame, app, chunks[2]),
            ViewId::Feed => feed::render(frame, app, chunks[2]),
            ViewId::Decisions => decisions::render(frame, app, chunks[2]),
            ViewId::Strategist => strategist::render(frame, app, chunks[2]),
            ViewId::Legs => legs::render(frame, app, chunks[2]),
            ViewId::System => system::render(frame, app, chunks[2]),
        }
    }

    render_footer(frame, app, chunks[3]);

    let modal_open = matches!(
        app.input_mode,
        InputMode::CommandPalette { .. } | InputMode::HelpOverlay | InputMode::StopConfirmModal
    );
    if !modal_open {
        render_toasts(frame, app, area);
    }

    match &app.input_mode {
        InputMode::CommandPalette { query, selected } => {
            render_command_palette(frame, area, query, *selected);
        }
        InputMode::HelpOverlay => render_help_overlay(frame, area),
        InputMode::StopConfirmModal => render_stop_modal(frame, app, area),
        _ => {}
    }
}

fn render_telemetry_strip(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let compact = area.width < 115;
    let brand = if compact {
        " ◆ HX "
    } else {
        " ◆ HX // MISSION CONTROL "
    };
    let mut spans: Vec<Span<'static>> = vec![
        Span::styled(
            brand,
            Style::default()
                .bg(BG_HEADER)
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", header_style()),
    ];

    if app.demo_mode {
        spans.push(pill("DEMO", SEM_GOLD));
        spans.push(Span::styled(" ", header_style()));
    }

    if let Some(ref status) = app.snapshot.status {
        let hb_fresh = status
            .controls
            .last_heartbeat
            .as_deref()
            .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
            .is_some_and(|dt| {
                Utc::now().signed_duration_since(dt.with_timezone(&Utc)) < Duration::minutes(5)
            });
        let alive = status.controls.supervisor_running || hb_fresh;
        let hb = app.anim.heartbeat_glyph(alive);
        let hb_color = if status.controls.stop_file_present {
            SEM_CRIMSON
        } else if alive {
            SEM_EMERALD
        } else {
            SEM_AMBER
        };
        let sup_label = if status.controls.supervisor_running {
            "LIVE"
        } else if hb_fresh {
            "IDLE"
        } else if status.controls.last_heartbeat.is_some() {
            "STALE"
        } else {
            "DOWN"
        };
        spans.push(Span::styled(
            format!("{hb} {sup_label}"),
            Style::default()
                .bg(BG_HEADER)
                .fg(hb_color)
                .add_modifier(Modifier::BOLD),
        ));

        // Critical control flags FIRST so they are NEVER pushed off-screen on narrow terminals!
        if status.controls.stop_file_present {
            spans.push(Span::styled(" ", header_style()));
            spans.push(pill("STOP", SEM_CRIMSON));
        }
        if status.controls.paused {
            spans.push(Span::styled(" ", header_style()));
            spans.push(pill("PAUSED", SEM_AMBER));
        }
        if status.card.frozen
            || app
                .snapshot
                .hard_header
                .as_ref()
                .is_some_and(|h| h.judge_frozen)
        {
            spans.push(Span::styled(" ", header_style()));
            spans.push(pill("FROZEN", SEM_CRIMSON));
        }

        // Lease countdown
        let lease_txt = match status.controls.lease_remaining_secs {
            Some(rem) if rem > 0 => {
                let d = format_duration_short(Duration::seconds(rem));
                if compact {
                    format!(" {d} ")
                } else {
                    format!(" LEASE {d} ")
                }
            }
            Some(_) => {
                if compact {
                    " EXP ".to_string()
                } else {
                    " LEASE EXPIRED ".to_string()
                }
            }
            None => {
                if compact {
                    " NO-L ".to_string()
                } else {
                    " NO LEASE ".to_string()
                }
            }
        };
        let lease_color = match status.controls.lease_remaining_secs {
            Some(rem) if rem > 3600 => SEM_EMERALD,
            Some(rem) if rem > 0 => SEM_AMBER,
            _ => TEXT_MUTED,
        };
        spans.push(Span::styled(
            if compact { "│" } else { " │ " },
            Style::default().bg(BG_HEADER).fg(BORDER_DIM),
        ));
        spans.push(Span::styled(
            lease_txt,
            Style::default().bg(BG_HEADER).fg(lease_color),
        ));

        // Active goal & strategist badge
        if let Some(ref gid) = app.snapshot.active_goal_id {
            let mode_s = if app.snapshot.strategist_enabled {
                format!("{}:{}", gid, app.snapshot.strategist_mode.as_str())
            } else {
                format!("{gid}:off")
            };
            spans.push(Span::styled(
                if compact { "│" } else { " │ " },
                Style::default().bg(BG_HEADER).fg(BORDER_DIM),
            ));
            spans.push(soft_pill(mode_s, SEM_VIOLET));
        }

        // Unsteered lane protected badge (strictly gated on active unsteered lane!)
        if app.snapshot.strategist_unsteered_lane.is_some() {
            spans.push(Span::styled(" ", header_style()));
            let badge = if compact {
                "UNSTEERED"
            } else {
                "UNSTEERED LANE PROTECTED"
            };
            spans.push(soft_pill(badge, SEM_GOLD));
        }
    } else {
        spans.push(soft_pill("UNINITIALIZED", SEM_AMBER));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(header_style()),
        area,
    );
}

fn render_nav_bar(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let pending_decisions = app.snapshot.waiting_proposals.len()
        + app.snapshot.approvals.len()
        + app.snapshot.blind_pairs.len();
    let running_legs = app
        .snapshot
        .legs
        .iter()
        .filter(|l| matches!(l.state.as_str(), "running" | "starting"))
        .count();
    let ultra_compact = area.width < 62;
    let compact = area.width < 102;

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor_x = area.x;

    for v in ViewId::ALL {
        let label = if ultra_compact {
            let short = match v {
                ViewId::Cockpit => "C",
                ViewId::Feed => "F",
                ViewId::Decisions => "D",
                ViewId::Strategist => "S",
                ViewId::Legs => "L",
                ViewId::System => "Y",
            };
            let badge = match v {
                ViewId::Decisions if pending_decisions > 0 => "!",
                ViewId::Legs if running_legs > 0 => "*",
                _ => "",
            };
            format!(" {}{short}{badge} ", v.number())
        } else if compact {
            let short = match v {
                ViewId::Cockpit => "Cockpit",
                ViewId::Feed => "Feed",
                ViewId::Decisions => "Dec",
                ViewId::Strategist => "Strat",
                ViewId::Legs => "Legs",
                ViewId::System => "Sys",
            };
            let badge = match v {
                ViewId::Decisions if pending_decisions > 0 => format!("({pending_decisions})"),
                ViewId::Legs if running_legs > 0 => app.anim.spinner_glyph().to_string(),
                _ => String::new(),
            };
            format!(" {}:{short}{badge} ", v.number())
        } else {
            let badge = match v {
                ViewId::Decisions if pending_decisions > 0 => format!(" ({pending_decisions})"),
                ViewId::Legs if running_legs > 0 => format!(" {}", app.anim.spinner_glyph()),
                _ => String::new(),
            };
            format!(" [{}] {}{} ", v.number(), v.label(), badge)
        };
        let width = label.chars().count() as u16;
        let tab_rect = Rect::new(
            cursor_x,
            area.y,
            width.min(area.x.saturating_add(area.width).saturating_sub(cursor_x)),
            1,
        );
        if tab_rect.width > 0 {
            app.hitboxes.push((tab_rect, ClickTarget::NavTab(v)));
        }
        cursor_x = cursor_x.saturating_add(width + 1);

        let style = if app.view == v {
            Style::default()
                .bg(ACCENT_CYAN)
                .fg(BG_CANVAS)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(BG_CARD).fg(TEXT_SECONDARY)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::styled(" ", Style::default().bg(BG_CANVAS)));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(canvas_style()),
        area,
    );
}

fn render_onboarding(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let box_area = centered_rect(76, 65, area);
    let block = accent_card_block(
        Line::from(vec![
            Span::raw(" "),
            pill("WELCOME", ACCENT_CYAN),
            Span::styled(
                " No initialized ledger found ",
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        ACCENT_CYAN,
    );

    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            "  No swarmness ledger (`ledger/events.jsonl`) was found in the selected HX_HOME.",
            Style::default().fg(TEXT_PRIMARY),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "  Quick-Start Commands:",
            Style::default()
                .fg(SEM_EMERALD)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled("    • ", Style::default().fg(ACCENT_CYAN)),
            Span::styled(
                "hx tui --demo",
                Style::default().fg(SEM_GOLD).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "   Launch a full interactive temporary Mission Control sandbox",
                secondary_style(),
            ),
        ]),
        Line::from(vec![
            Span::styled("    • ", Style::default().fg(ACCENT_CYAN)),
            Span::styled("hx goal new --from-pack", Style::default().fg(TEXT_PRIMARY)),
            Span::styled(
                "   Initialize a new goal charter from a pack",
                secondary_style(),
            ),
        ]),
        Line::from(vec![
            Span::styled("    • ", Style::default().fg(ACCENT_CYAN)),
            Span::styled("hx doctor", Style::default().fg(TEXT_PRIMARY)),
            Span::styled(
                "                 Run offline D-01..D-25 environment checks",
                secondary_style(),
            ),
        ]),
        Line::from(vec![
            Span::styled("    • ", Style::default().fg(ACCENT_CYAN)),
            Span::styled("hx status", Style::default().fg(TEXT_PRIMARY)),
            Span::styled(
                "                 Read one-screen telemetry directly from the ledger",
                secondary_style(),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "  Press [r] to re-scan, [Ctrl+P] for command palette, [?] for help, or [q] to quit.",
            muted_style(),
        )),
    ];

    if let Some(ref err) = app.snapshot.last_error {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!("  Note: {err}"),
            Style::default().fg(SEM_AMBER),
        )));
    }

    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        box_area,
    );
}

fn render_footer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let context_hints = match &app.input_mode {
        InputMode::Normal => match app.view {
            ViewId::Cockpit => {
                if app.demo_mode {
                    "j/k Feed • Enter Open • d Decisions • Space DemoTick • Ctrl+P Palette • ? Help • q Quit"
                } else {
                    "j/k Feed • Enter Open • d Decisions • Ctrl+P Palette • ? Help • q Quit"
                }
            }
            ViewId::Feed => {
                "j/k Select • h/l Filter • d Debrief Leg • Ctrl+P Palette • ? Help • q Quit"
            }
            ViewId::Decisions => match app.decision_tab {
                crate::app::DecisionTab::Proposals => {
                    "h/l Sub-tab • j/k Select • a Accept • x Reject • Ctrl+P Palette • q Quit"
                }
                crate::app::DecisionTab::Approvals => {
                    "h/l Sub-tab • j/k Select • a Approve • x Decline • Ctrl+P Palette • q Quit"
                }
                crate::app::DecisionTab::BlindRate => {
                    "h/l Sub-tab • 1/← Left • 2/→ Right • = Tie • s Skip • j/k Scroll • q Quit"
                }
            },
            ViewId::Strategist => {
                "i Talk • m Mode • e Enable/Disable • R Reset Notebook • j/k Scroll • q Quit"
            }
            ViewId::Legs => {
                "j/k Leg • h/l Studio Tab • PgUp/Dn Scroll • i Isolated Debrief • q Quit"
            }
            ViewId::System => {
                "j/k Slot • [/] Cap ±5% • Spc Toggle • +/- Fleet • L Lease • P Pause • S STOP • q Quit"
            }
        },
        InputMode::ProposalRejectReason { .. } => {
            "Type rejection reason • Enter Confirm Reject • Esc Cancel"
        }
        InputMode::StrategistCompose { .. } => "INSERT (hx talk) • Enter Send • Esc Normal Mode",
        InputMode::DebriefCompose { .. } => {
            "INSERT (1-on-1 Isolated Debrief) • Enter Send • Esc Normal Mode"
        }
        InputMode::CommandPalette { .. } => {
            "Type to filter • ↑/↓ Select • Enter Execute • Esc Close"
        }
        InputMode::HelpOverlay => "Esc / ? / q Close Help",
        InputMode::StopConfirmModal => "y / Enter Confirm STOP Toggle • n / Esc Cancel",
    };

    let line = Line::from(vec![
        Span::styled(
            " 1-6/Tab Views │ ",
            Style::default()
                .bg(BG_HEADER)
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            truncate_ellipsis(context_hints, area.width.saturating_sub(18) as usize),
            Style::default().bg(BG_HEADER).fg(TEXT_SECONDARY),
        ),
    ]);
    frame.render_widget(Paragraph::new(line).style(header_style()), area);
}

fn render_toasts(frame: &mut Frame<'_>, app: &App, area: Rect) {
    if app.anim.toasts.is_empty() || area.width < 30 || area.height < 8 {
        return;
    }
    let toast_w = 42u16.min(area.width.saturating_sub(4));
    let toast_h = 3u16;
    let mut bottom_y = area.y + area.height.saturating_sub(2);

    for toast in app.anim.toasts.iter().rev() {
        if bottom_y < area.y + toast_h + 2 {
            break;
        }
        let prog = toast.slide_progress();
        let slide_offset = ((1.0 - prog) * (toast_w as f32 * 0.45)).round() as u16;
        let x = area
            .x
            .saturating_add(area.width)
            .saturating_sub(toast_w + 1)
            .saturating_add(slide_offset)
            .min(area.x + area.width.saturating_sub(4));
        let y = bottom_y.saturating_sub(toast_h);
        let avail_w = (area.x + area.width).saturating_sub(x);
        if avail_w < 12 {
            continue;
        }
        let rect = Rect::new(x, y, toast_w.min(avail_w), toast_h);
        let accent = toast.kind.accent_color();
        frame.render_widget(Clear, rect);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(accent))
            .style(Style::default().bg(BG_HEADER).fg(TEXT_PRIMARY))
            .title(Line::from(vec![Span::styled(
                format!(" {} {} ", toast.kind.icon(), toast.title),
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            )]));
        let body = truncate_ellipsis(&toast.body, rect.width.saturating_sub(3) as usize);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {body}"),
                Style::default().fg(TEXT_PRIMARY),
            )))
            .block(block),
            rect,
        );
        bottom_y = y.saturating_sub(1);
    }
}

fn render_command_palette(frame: &mut Frame<'_>, area: Rect, query: &str, selected: usize) {
    let rect = centered_rect(64, 60, area);
    frame.render_widget(Clear, rect);

    let outer = accent_card_block(
        Line::from(vec![
            Span::raw(" "),
            pill("COMMAND PALETTE", ACCENT_CYAN),
            Span::styled(" Fuzzy Search ", secondary_style()),
        ]),
        ACCENT_CYAN,
    );
    let inner = outer.inner(rect);
    frame.render_widget(outer, rect);

    if inner.height < 3 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    let max_input_w = chunks[0].width.saturating_sub(5) as usize;
    let visible_query = tail_window(query, max_input_w);
    let prompt = Line::from(vec![
        Span::styled(
            " > ",
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(visible_query, Style::default().fg(TEXT_PRIMARY)),
        Span::styled("█", Style::default().fg(ACCENT_CYAN)),
    ]);
    frame.render_widget(Paragraph::new(prompt).style(header_style()), chunks[0]);

    let cmds = App::filtered_palette_commands(query);
    let inner_w = chunks[1].width as usize;
    let visible_rows = chunks[1].height.max(1) as usize;
    let start = selected
        .saturating_sub(visible_rows / 2)
        .min(cmds.len().saturating_sub(visible_rows));
    let items: Vec<ListItem<'_>> = cmds
        .iter()
        .enumerate()
        .skip(start)
        .take(visible_rows)
        .map(|(idx, cmd)| {
            let is_sel = idx == selected;
            let prefix = if is_sel { " ▸ " } else { "   " };
            let hint_str = format!(" [{}]", cmd.hint);
            let reserved = 3 + hint_str.chars().count() + 1;
            let max_label = inner_w.saturating_sub(reserved).max(8);
            let label = truncate_ellipsis(cmd.label, max_label);
            let line = Line::from(vec![
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(if is_sel { ACCENT_CYAN } else { TEXT_MUTED })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    label,
                    if is_sel {
                        selected_style()
                    } else {
                        Style::default().fg(TEXT_PRIMARY)
                    },
                ),
                Span::styled(hint_str, muted_style()),
            ]);
            ListItem::new(line).style(if is_sel {
                selected_style()
            } else {
                Style::default()
            })
        })
        .collect();

    frame.render_widget(
        List::new(items).style(Style::default().bg(BG_CARD)),
        chunks[1],
    );
}

fn render_help_overlay(frame: &mut Frame<'_>, area: Rect) {
    let rect = if area.width < 100 || area.height < 30 {
        centered_rect(94, 92, area)
    } else {
        centered_rect(74, 72, area)
    };
    frame.render_widget(Clear, rect);

    let block = accent_card_block(
        Line::from(vec![
            Span::raw(" "),
            pill("HELP", ACCENT_CYAN),
            Span::styled(
                " Mission Control Keybinds ",
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        ACCENT_CYAN,
    );

    let lines = vec![
        Line::from(Span::styled(
            " Global Navigation",
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  1–6 / Tab / Click  Switch views • Ctrl+P or :  Command Palette"),
        Line::from("  r Refresh • Space Demo tick • ? Help • q / Ctrl+C Quit"),
        Line::from(""),
        Line::from(Span::styled(
            " [2] Feed & [3] Decisions",
            Style::default().fg(SEM_VIOLET).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Feed: h/l Filter • j/k Select • d Jump to 1-on-1 Leg Debrief"),
        Line::from("  Proposals: a Accept (ask/pin/route) • x Reject │ Approvals: a/x"),
        Line::from("  Blind A/B: 1/← Left • 2/→ Right • = Tie • s Skip (0 lineage)"),
        Line::from(""),
        Line::from(Span::styled(
            " [4] Strategist, [5] Legs & Debrief, [6] System",
            Style::default()
                .fg(SEM_EMERALD)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  Strategist: i Talk (ask/route) • m Mode • e On/Off • R Reset NB"),
        Line::from("  Legs/Debrief: h/l Tab • i Isolated Chat (running refused)"),
        Line::from("  System: j/k Slot • [/] Cap ±5% • Spc On/Off • +/- Fleet"),
        Line::from("  Controls: L Lease +12h • P Pause • S STOP • J/K Doctor"),
        Line::from(""),
        Line::from(Span::styled(
            " Pure judge • Embargoes honored • No unattended live calls",
            muted_style(),
        )),
    ];

    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        rect,
    );
}

fn render_stop_modal(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let rect = centered_rect(54, 34, area);
    frame.render_widget(Clear, rect);

    let stop_present = app
        .snapshot
        .status
        .as_ref()
        .is_some_and(|s| s.controls.stop_file_present);
    let (title, prompt, accent) = if stop_present {
        (
            "CLEAR STOP FILE",
            "Remove $HX_HOME/STOP and resume leg dispatching?",
            SEM_EMERALD,
        )
    } else {
        (
            "ENGAGE EMERGENCY STOP",
            "Write $HX_HOME/STOP and halt all leg dispatching immediately?",
            SEM_CRIMSON,
        )
    };

    let block = accent_card_block(
        Line::from(vec![Span::raw(" "), pill(title, accent), Span::raw(" ")]),
        accent,
    );
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            prompt,
            Style::default()
                .fg(TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            pill("Y / ENTER", accent),
            Span::raw(" Confirm    "),
            soft_pill("N / ESC", TEXT_SECONDARY),
            Span::raw(" Cancel"),
        ]),
    ];

    frame.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .block(block)
            .wrap(Wrap { trim: false }),
        rect,
    );
}
