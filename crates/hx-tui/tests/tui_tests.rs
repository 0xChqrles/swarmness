//! Comprehensive headless TestBackend tests for Precision Mission Control (`hx-tui`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use hx_core::{build_team_feed, list_proposals, Ledger};
use hx_tui::anim::{AnimState, SpringValue};
use hx_tui::app::{App, DecisionTab, FeedFilter, InputMode, ViewId};
use hx_tui::demo::DemoWorkspace;
use hx_tui::ui;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use tempfile::TempDir;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn render_to_string(app: &mut App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create TestBackend terminal");
    terminal
        .draw(|frame| ui::render(frame, app))
        .expect("draw frame cleanly");
    let buf = terminal.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn type_str(app: &mut App, s: &str) {
    for ch in s.chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
}

#[test]
fn renders_all_views_and_overlays_across_three_sizes_without_panics() {
    let demo = DemoWorkspace::create().expect("seed demo workspace");
    let mut app = App::new(demo.home.clone(), true);
    // Advance animations so springs settle nicely.
    for _ in 0..45 {
        app.tick(1.0 / 30.0);
    }

    let sizes = [(80, 24), (120, 36), (180, 50)];

    for &(w, h) in &sizes {
        // [1] Cockpit
        app.switch_view(ViewId::Cockpit);
        let frame = render_to_string(&mut app, w, h);
        assert!(frame.contains("HX"), "Cockpit brand at {w}x{h}");
        assert!(
            frame.contains("CHAMPION & STACK"),
            "Cockpit stack at {w}x{h}"
        );
        assert!(frame.contains("QUOTA"), "Cockpit quota at {w}x{h}");
        assert!(
            frame.contains("│=Q"),
            "Cockpit quota reserve marker at {w}x{h}"
        );
        assert!(
            frame.contains("NEEDS YOUR DECISION"),
            "Cockpit decisions at {w}x{h}"
        );
        assert!(
            frame.contains("6:Sys") || frame.contains("[6] System"),
            "All 6 nav tabs fit cleanly at {w}x{h}"
        );

        // [2] Feed
        app.switch_view(ViewId::Feed);
        let frame = render_to_string(&mut app, w, h);
        assert!(
            frame.contains("CHRONOLOGICAL STREAM"),
            "Feed list at {w}x{h}"
        );
        assert!(
            frame.contains("EMB:2") || frame.contains("EMBARGO SHIELD: 2"),
            "Embargo shield count visible at {w}x{h}"
        );

        // [3] Decisions — all 3 sub-tabs
        app.switch_view(ViewId::Decisions);
        app.decision_tab = DecisionTab::Proposals;
        let frame = render_to_string(&mut app, w, h);
        assert!(frame.contains("WAITING PROPOSALS"), "Proposals at {w}x{h}");

        app.decision_tab = DecisionTab::Approvals;
        let frame = render_to_string(&mut app, w, h);
        assert!(frame.contains("PENDING APPROVALS"), "Approvals at {w}x{h}");

        app.decision_tab = DecisionTab::BlindRate;
        let frame = render_to_string(&mut app, w, h);
        assert!(frame.contains("Candidate A (Left)"), "Blind A at {w}x{h}");
        assert!(frame.contains("Candidate B (Right)"), "Blind B at {w}x{h}");
        assert!(
            !frame.contains("Summary A:") && !frame.contains("Summary B:"),
            "No conflicting Summary A/B prefixes at {w}x{h}"
        );

        // [4] Strategist
        app.switch_view(ViewId::Strategist);
        let frame = render_to_string(&mut app, w, h);
        assert!(
            frame.contains("LEDGER TRUTH"),
            "Immutable banner at {w}x{h}"
        );
        assert!(
            frame.contains("UNFROZEN"),
            "Freeze status visible at {w}x{h}"
        );
        assert!(
            frame.contains("/0.05"),
            "Share denominator visible at {w}x{h}"
        );
        assert!(frame.contains("STRATEGIST TIMELINE"), "Timeline at {w}x{h}");

        // [5] Legs & Debrief
        app.switch_view(ViewId::Legs);
        let frame = render_to_string(&mut app, w, h);
        assert!(frame.contains("FLEET ROSTER"), "Fleet roster at {w}x{h}");
        assert!(
            frame.contains("+0.68"),
            "Unsteered leg delta visible at {w}x{h}"
        );

        // [6] System
        app.switch_view(ViewId::System);
        let frame = render_to_string(&mut app, w, h);
        assert!(frame.contains("HX DOCTOR MATRIX"), "Doctor grid at {w}x{h}");
        assert!(
            frame.contains("OWNER CONTROLS"),
            "Owner controls at {w}x{h}"
        );
        assert!(
            frame.contains("Refresh"),
            "Refresh control visible at {w}x{h}"
        );

        // Command Palette overlay
        app.input_mode = InputMode::CommandPalette {
            query: "rate".to_string(),
            selected: 0,
        };
        let frame = render_to_string(&mut app, w, h);
        assert!(
            frame.contains("COMMAND PALETTE"),
            "Command palette at {w}x{h}"
        );

        // Help Overlay
        app.input_mode = InputMode::HelpOverlay;
        let frame = render_to_string(&mut app, w, h);
        assert!(frame.contains("HELP"), "Help overlay at {w}x{h}");
        assert!(
            frame.contains("Blind A/B"),
            "Help Blind A/B fits at {w}x{h}"
        );
        assert!(
            frame.contains("System:"),
            "Help System section fits at {w}x{h}"
        );

        // STOP Modal
        app.input_mode = InputMode::StopConfirmModal;
        let frame = render_to_string(&mut app, w, h);
        assert!(frame.contains("STOP"), "STOP modal at {w}x{h}");

        app.input_mode = InputMode::Normal;
    }
}

#[test]
fn uninitialized_home_shows_sleek_onboarding_screen() {
    let empty_dir = TempDir::new().expect("tempdir");
    let mut app = App::new(empty_dir.path().to_path_buf(), false);
    assert!(!app.snapshot.initialized);
    let frame = render_to_string(&mut app, 120, 36);
    assert!(frame.contains("WELCOME"));
    assert!(frame.contains("hx tui --demo"));
    assert!(frame.contains("hx goal new --from-pack"));
}

#[test]
fn proposal_accept_and_reject_mutate_real_ledger_and_emit_toast() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);
    app.switch_view(ViewId::Decisions);
    app.decision_tab = DecisionTab::Proposals;

    let initial_waiting = app.snapshot.waiting_proposals.len();
    assert_eq!(initial_waiting, 3);
    let first_id = app.snapshot.waiting_proposals[0].id.clone();

    // Press `a` to accept first waiting proposal on real ledger.
    app.handle_key(key(KeyCode::Char('a')));
    assert_eq!(app.snapshot.waiting_proposals.len(), 2);
    assert!(
        app.anim
            .toasts
            .iter()
            .any(|t| t.title.contains("Proposal Accepted")),
        "accept emits toast"
    );

    let ledger = Ledger::open(&demo.home).expect("open ledger");
    let accepted = list_proposals(&ledger, None, Some("accepted")).expect("list accepted");
    assert!(
        accepted.iter().any(|p| p.id == first_id),
        "first proposal accepted in real ledger"
    );
    drop(ledger);

    // Press `x`, type inline reason, press Enter to reject next proposal.
    let second_id = app.snapshot.waiting_proposals[0].id.clone();
    app.handle_key(key(KeyCode::Char('x')));
    assert!(matches!(
        app.input_mode,
        InputMode::ProposalRejectReason { .. }
    ));
    type_str(&mut app, "defer until after combine");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.snapshot.waiting_proposals.len(), 1);
    assert!(
        app.anim
            .toasts
            .iter()
            .any(|t| t.title.contains("Proposal Rejected")),
        "reject emits toast"
    );

    let ledger = Ledger::open(&demo.home).expect("open ledger");
    let rejected = list_proposals(&ledger, None, Some("rejected")).expect("list rejected");
    let rec = rejected
        .iter()
        .find(|p| p.id == second_id)
        .expect("rejected proposal recorded");
    assert_eq!(rec.reason.as_deref(), Some("defer until after combine"));
}

#[test]
fn embargoed_records_never_rendered_in_feed_or_cockpit() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);

    assert!(
        app.snapshot.team_feed.withheld_embargoed >= 2,
        "demo ledger must have withheld embargoed items (leg l5 + claim c3)"
    );

    // Check Cockpit rendering.
    app.switch_view(ViewId::Cockpit);
    let cockpit = render_to_string(&mut app, 160, 44);
    assert!(!cockpit.contains("EMBARGOED_SECRET"));
    assert!(!cockpit.contains("l5"));
    assert!(cockpit.contains("EMBARGOED:"));

    // Check Feed across EVERY filter chip.
    app.switch_view(ViewId::Feed);
    for filter in FeedFilter::ALL {
        app.feed_filter = filter;
        app.feed_idx = 0;
        let frame = render_to_string(&mut app, 160, 44);
        assert!(
            !frame.contains("EMBARGOED_SECRET"),
            "embargoed secret leaked under filter {filter:?}"
        );
        assert!(
            !frame.contains("DO_NOT_LEAK"),
            "embargoed claim leaked under filter {filter:?}"
        );
        assert!(
            frame.contains("EMBARGO SHIELD"),
            "embargo shield must remain visible under filter {filter:?}"
        );
    }
}

#[test]
fn running_leg_refuses_debrief_and_closed_leg_records_isolated_debrief() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);
    app.switch_view(ViewId::Legs);

    // Select the running leg (`l4` is sorted first because running legs come first).
    let running_pos = app
        .snapshot
        .legs
        .iter()
        .position(|l| l.state == "running")
        .expect("demo has a running leg");
    app.leg_idx = running_pos;
    let frame = render_to_string(&mut app, 140, 38);
    assert!(frame.contains("LEG_RUNNING"));
    assert!(frame.contains("Debrief refused while"));

    // Pressing `i` on a running leg refuses immediately and never enters DebriefCompose.
    app.handle_key(key(KeyCode::Char('i')));
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.anim.toasts.iter().any(|t| t.title == "LEG_RUNNING"));

    // Now select closed unsteered leg (`l2`).
    let closed_pos = app
        .snapshot
        .legs
        .iter()
        .position(|l| l.id == "l2")
        .expect("demo has closed leg l2");
    app.leg_idx = closed_pos;
    let frame = render_to_string(&mut app, 140, 38);
    assert!(frame.contains("ISOLATED"));
    assert!(frame.contains("./ask measure & done disabled"));

    // Send a 1-on-1 isolated debrief message with unique sentinel string.
    let sentinel = "DEBRIEF_PRIVATE_SENTINEL_7741";
    app.handle_key(key(KeyCode::Char('i')));
    assert!(matches!(app.input_mode, InputMode::DebriefCompose { .. }));
    type_str(&mut app, sentinel);
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.input_mode, InputMode::Normal);

    // Verify `debrief.recorded` event persisted in real ledger and history updated.
    let ledger = Ledger::open(&demo.home).expect("open ledger");
    let events = ledger.all_events().expect("events");
    assert!(
        events.iter().any(|e| e.event_type == "debrief.recorded"),
        "debrief.recorded must be persisted to ledger"
    );

    // Verify isolation: sentinel NEVER leaks into `build_team_feed`!
    let feed = build_team_feed(&ledger, None, None).expect("build feed");
    let feed_json = serde_json::to_string(&feed).unwrap();
    assert!(
        !feed_json.contains(sentinel),
        "debrief transcript must NEVER leak into team feed"
    );

    // Verify no fabricated diff_preview exists in leg metadata.
    for leg in &app.snapshot.legs {
        assert!(
            !leg.diff_preview.contains("src/kernel.rs"),
            "diff_preview must use real ledger metadata, never fabricated diffs"
        );
    }

    // Verify rendered studio shows the recorded turn.
    let frame_after = render_to_string(&mut app, 140, 38);
    assert!(frame_after.contains(sentinel));
}

#[test]
fn blind_ab_rating_hides_lineage_and_model_labels_and_records_vote() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);
    app.switch_view(ViewId::Decisions);
    app.decision_tab = DecisionTab::BlindRate;

    let initial_pairs = app.snapshot.blind_pairs.len();
    assert_eq!(initial_pairs, 3);

    let frame = render_to_string(&mut app, 140, 38);
    assert!(frame.contains("Candidate A (Left)"));
    assert!(frame.contains("Candidate B (Right)"));
    assert!(frame.contains("ZERO LINEAGE / MODEL LABELS"));

    // Strictly assert ZERO hidden lineage or source tokens ever leak to the rendered screen!
    for forbidden in [
        "claude-hidden-lineage",
        "gpt-hidden-lineage",
        "gemini-hidden-lineage",
        "secret_lineage_alpha",
        "secret_lineage_beta",
        "secret_lineage_gamma",
        "secret_lineage_delta",
    ] {
        assert!(
            !frame.contains(forbidden),
            "blind A/B screen leaked forbidden metadata: {forbidden}"
        );
    }

    // Cast blind vote via `1` (Prefer Left).
    app.handle_key(key(KeyCode::Char('1')));
    assert_eq!(app.snapshot.blind_pairs.len(), initial_pairs - 1);
    assert!(app.snapshot.owner_rating_minutes_used > 0.0);

    let ledger = Ledger::open(&demo.home).expect("open ledger");
    let events = ledger.all_events().expect("events");
    assert!(
        events
            .iter()
            .any(|e| e.event_type == "rating.recorded" && e.by == "owner"),
        "rating.recorded by owner must be persisted"
    );
}

#[test]
fn strategist_talk_renders_immutable_truth_cites_real_ids_and_stages_proposal() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);
    app.switch_view(ViewId::Strategist);

    let frame = render_to_string(&mut app, 140, 38);
    assert!(frame.contains("LEDGER TRUTH"));
    assert!(frame.contains("IMMUTABLE"));
    assert!(frame.contains("UNSTEERED LANE PROTECTED"));

    let before_props = app.snapshot.waiting_proposals.len();
    app.handle_key(key(KeyCode::Char('i')));
    assert!(matches!(
        app.input_mode,
        InputMode::StrategistCompose { .. }
    ));
    type_str(&mut app, "Please propose a follow-up accounting check");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.input_mode, InputMode::Normal);

    // Proposal count increased by 1 and strategist cited real record IDs (`v3` or `c1`).
    assert_eq!(app.snapshot.waiting_proposals.len(), before_props + 1);
    let bubbles = app.combined_strategist_bubbles();
    let latest_strat = bubbles
        .iter()
        .rev()
        .find(|b| b.role == "strategist")
        .expect("strategist reply recorded");
    assert!(
        !latest_strat.cited_ids.is_empty(),
        "strategist reply must cite real ledger IDs: {}",
        latest_strat.text
    );

    // Verify mode toggle (`m`) persists cleanly.
    app.handle_key(key(KeyCode::Char('m')));
    assert_eq!(app.snapshot.strategist_mode, hx_core::StrategistMode::File);
    app.handle_key(key(KeyCode::Char('m')));
    assert_eq!(
        app.snapshot.strategist_mode,
        hx_core::StrategistMode::Propose
    );
}

#[test]
fn spring_animation_converges_deterministically_without_overshoot() {
    let mut s = SpringValue::new(0.0, 0.85);
    let mut prev = s.value;
    for _ in 0..60 {
        s.step(1.0 / 30.0);
        // Critically damped spring starting with zero velocity is monotonically non-decreasing
        // and never overshoots target!
        assert!(s.value >= prev - 1e-9, "monotonic approach");
        assert!(s.value <= 0.85 + 1e-6, "zero overshoot");
        prev = s.value;
    }
    assert!(s.is_settled());
    assert!((s.value - 0.85).abs() < 1e-3);

    // Verify AnimState spinner/heartbeat determinism & toast expiration.
    let mut anim = AnimState::new();
    anim.set_spring_target("chance", 0.78);
    anim.push_toast(hx_tui::anim::ToastKind::Success, "Test", "Body");
    for _ in 0..150 {
        anim.tick(1.0 / 30.0);
    }
    assert!((anim.spring_value("chance", 0.0) - 0.78).abs() < 1e-3);
    assert!(anim.toasts.is_empty(), "toast auto-fades after TTL");
}

#[test]
fn system_controls_palette_and_mouse_navigation_work() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);

    // Render once to populate nav tab hitboxes, then click on `[6] System` tab.
    let _ = render_to_string(&mut app, 140, 38);
    let sys_rect = app
        .hitboxes
        .iter()
        .find_map(|(r, t)| (*t == hx_tui::app::ClickTarget::NavTab(ViewId::System)).then_some(*r))
        .expect("System nav tab hitbox registered");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: sys_rect.x + 1,
        row: sys_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.view, ViewId::System);

    // Pause (`P`) and Resume (`P`).
    app.handle_key(key(KeyCode::Char('P')));
    assert!(app.snapshot.status.as_ref().unwrap().controls.paused);
    app.handle_key(key(KeyCode::Char('P')));
    assert!(!app.snapshot.status.as_ref().unwrap().controls.paused);

    // STOP modal (`S` -> `y` engages STOP; `S` -> `y` clears STOP).
    app.handle_key(key(KeyCode::Char('S')));
    assert_eq!(app.input_mode, InputMode::StopConfirmModal);
    app.handle_key(key(KeyCode::Char('y')));
    assert!(
        app.snapshot
            .status
            .as_ref()
            .unwrap()
            .controls
            .stop_file_present
    );
    assert!(demo.home.join("STOP").exists());

    // Check STOP badge stays visible even at compact 80x24 telemetry strip!
    let narrow_stop_frame = render_to_string(&mut app, 80, 24);
    assert!(
        narrow_stop_frame.contains(" STOP "),
        "STOP pill must remain visible at 80x24"
    );

    app.handle_key(key(KeyCode::Char('S')));
    app.handle_key(key(KeyCode::Char('y')));
    assert!(
        !app.snapshot
            .status
            .as_ref()
            .unwrap()
            .controls
            .stop_file_present
    );
    assert!(!demo.home.join("STOP").exists());

    // Fuzzy Command Palette (`Ctrl+P` -> "cockpit" -> Enter).
    app.handle_key(ctrl('p'));
    assert!(matches!(app.input_mode, InputMode::CommandPalette { .. }));
    type_str(&mut app, "cockpit");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.view, ViewId::Cockpit);

    // Demo Space tick advances simulation smoothly.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.demo_tick_count, 1);
}

#[test]
fn approvals_and_lease_extension_mutate_real_ledger() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);

    // Approvals: approve `a1` (`a`) then revoke (`x`).
    app.switch_view(ViewId::Decisions);
    app.decision_tab = DecisionTab::Approvals;
    assert!(!app.snapshot.approvals.is_empty());
    assert_eq!(app.snapshot.approvals[0].state_label(), "staged");

    app.handle_key(key(KeyCode::Char('a')));
    assert_eq!(app.snapshot.approvals[0].state_label(), "approved");
    assert!(app.anim.toasts.iter().any(|t| t.title == "Approved"));

    app.handle_key(key(KeyCode::Char('x')));
    assert_eq!(app.snapshot.approvals[0].state_label(), "staged");
    assert!(app.anim.toasts.iter().any(|t| t.title == "Declined"));

    // Lease extension (`L` in System).
    app.switch_view(ViewId::System);
    app.handle_key(key(KeyCode::Char('L')));
    assert!(app.anim.toasts.iter().any(|t| t.title == "Lease Extended"));
    let rem = app
        .snapshot
        .status
        .as_ref()
        .unwrap()
        .controls
        .lease_remaining_secs
        .expect("lease active");
    assert!(rem > 11 * 3600);
}
