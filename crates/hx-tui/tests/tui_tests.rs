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

#[test]
fn d1_read_only_refresh_and_live_supervisor_lock_guard() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let events_path = demo.home.join("ledger").join("events.jsonl");
    let before_bytes = std::fs::read(&events_path).expect("read events.jsonl");

    // Hold SupervisorLock to simulate a live supervisor.
    let _lock =
        hx_bench::supervisor::SupervisorLock::acquire(&demo.home).expect("acquire supervisor lock");

    // Read-only snapshot load must succeed without modifying events.jsonl or creating torn/.
    let snap = hx_tui::data::load_snapshot(&demo.home);
    assert!(snap.initialized);
    assert!(!snap.legs.is_empty());
    let after_bytes = std::fs::read(&events_path).expect("read events.jsonl after load");
    assert_eq!(
        before_bytes, after_bytes,
        "load_snapshot must be strictly read-only"
    );
    let torn_dir = demo.home.join("ledger").join("torn");
    assert!(
        !torn_dir.exists() || std::fs::read_dir(&torn_dir).unwrap().next().is_none(),
        "read-only refresh must never create torn fragments"
    );

    // Direct ledger mutations must refuse while SupervisorLock is held.
    let err = hx_tui::actions::action_accept_proposal(&demo.home, "pr1")
        .expect_err("accept must refuse while supervisor lock is held");
    assert!(
        err.to_string().contains("single-writer") || err.to_string().contains("Supervisor"),
        "unexpected error: {err}"
    );
    let err2 = hx_tui::actions::action_toggle_strategist_enabled(&demo.home, "g1", true)
        .expect_err("toggle must refuse while supervisor lock is held");
    assert!(
        err2.to_string().contains("single-writer") || err2.to_string().contains("Supervisor"),
        "unexpected error: {err2}"
    );
}

#[test]
fn real_anchor_set_schema_loads_blind_pairs_preserves_orientation_and_enforces_budget() {
    let dir = TempDir::new().expect("tempdir");
    let home = dir.path();
    let mut ledger = Ledger::open(home).expect("open ledger");

    // Record goal with a tight 1.5 min weekly owner rating budget so 1 rating fills the cap.
    let charter = r#"
[goal]
statement = "Test real anchor set rating"
horizon = "2027-01-01T00:00:00Z"
class = "private"

[done]
text = "Complete test"

[budget]
owner_minutes_per_week = 1.5
"#;
    hx_core::record_charter(&mut ledger, "g1", charter, "owner").expect("record charter");

    // Store item text blobs WITHOUT storing a blob at `set_hash` (matching real `record_anchor_set`).
    let b1 = ledger
        .store_blob(b"Candidate alpha output text")
        .expect("blob 1");
    let b2 = ledger
        .store_blob(b"Candidate beta output text")
        .expect("blob 2");
    let b3 = ledger
        .store_blob(b"Candidate gamma output text")
        .expect("blob 3");
    let set_hash = hx_core::sha256_hex(b"canonical-hash-not-a-blob-file");
    ledger
        .append(
            "anchors.recorded",
            "bench",
            serde_json::json!({
                "id": "n99",
                "goal": "g1",
                "hash": set_hash,
                "items": [
                    {"id": "a1", "blob": b1, "source": "secret-src-1", "lineage": "hidden-lin-1"},
                    {"id": "a2", "blob": b2, "source": "secret-src-2", "lineage": "hidden-lin-2"},
                    {"id": "a3", "blob": b3, "source": "secret-src-3", "lineage": "hidden-lin-3"}
                ],
                "pairs": [
                    {"id": "p01", "a": "a1", "b": "a2", "use": "test"},
                    {"id": "p02", "a": "a2", "b": "a3", "use": "fit"}
                ],
                "lineages": ["hidden-lin-1", "hidden-lin-2", "hidden-lin-3"]
            }),
        )
        .expect("append anchors.recorded");
    drop(ledger);

    let mut app = App::new(home.to_path_buf(), false);
    assert_eq!(app.snapshot.blind_pairs.len(), 2);
    let p02_before = app
        .snapshot
        .blind_pairs
        .iter()
        .find(|p| p.pair_id == "p02")
        .expect("p02 present")
        .left_is_a;

    // Rate p01 -> p02 must keep EXACT same left_is_a orientation after refresh!
    app.switch_view(ViewId::Decisions);
    app.decision_tab = DecisionTab::BlindRate;
    app.handle_key(key(KeyCode::Char('1')));
    assert_eq!(app.snapshot.blind_pairs.len(), 1);
    assert_eq!(app.snapshot.blind_pairs[0].pair_id, "p02");
    assert_eq!(
        app.snapshot.blind_pairs[0].left_is_a, p02_before,
        "rating pair 0 must never flip remaining pair orientation"
    );

    // Budget is now 1.5 / 1.5 min -> voting again must be blocked by weekly budget cap!
    app.handle_key(key(KeyCode::Char('2')));
    assert_eq!(
        app.snapshot.blind_pairs.len(),
        1,
        "vote past weekly cap must not be recorded"
    );
    assert!(
        app.anim
            .toasts
            .iter()
            .any(|t| t.title.contains("Budget Cap")),
        "weekly budget cap toast must be shown"
    );
}

#[test]
fn non_demo_home_refuses_stub_strategist_and_stub_debrief_without_mutating_ledger() {
    let demo = DemoWorkspace::create().expect("seed workspace");
    let events_path = demo.home.join("ledger").join("events.jsonl");
    let before = std::fs::read_to_string(&events_path).expect("read events");

    // Launch with demo_mode = false (real $HX_HOME behavior).
    let mut app = App::new(demo.home.clone(), false);

    // Cockpit footer must NOT advertise Space DemoTick outside --demo.
    let cockpit = render_to_string(&mut app, 140, 36);
    assert!(!cockpit.contains("Space DemoTick"));

    // Strategist talk must refuse without pushing owner bubble or mutating ledger.
    app.switch_view(ViewId::Strategist);
    app.handle_key(key(KeyCode::Char('i')));
    assert_eq!(app.input_mode, InputMode::Normal);
    app.execute_strategist_talk("please propose something");
    assert!(
        app.local_owner_bubbles.is_empty(),
        "failed talk must not leave sticky owner bubble"
    );

    // Debrief on closed leg `l2` must also refuse outside --demo without mutating ledger.
    app.switch_view(ViewId::Legs);
    let l2_idx = app
        .snapshot
        .legs
        .iter()
        .position(|l| l.id == "l2")
        .expect("l2 present");
    app.leg_idx = l2_idx;
    app.handle_key(key(KeyCode::Char('i')));
    assert_eq!(app.input_mode, InputMode::Normal);
    app.execute_leg_debrief("why did this work?");

    let after = std::fs::read_to_string(&events_path).expect("read events after");
    assert_eq!(
        before, after,
        "non-demo TUI must NEVER write stub strategist or stub debrief events"
    );
}

#[test]
fn demo_ledger_verifies_approves_release_r1_renders_brief_and_surprise() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let ledger = Ledger::open_read_only(&demo.home).expect("open read-only");
    ledger
        .verify()
        .expect("demo ledger verify() must pass cleanly");
    drop(ledger);

    let mut app = App::new(demo.home.clone(), true);

    // Verify `l2` brief.md is non-empty, base_commit is populated, and unsteered surprise renders in Feed.
    let l2 = app
        .snapshot
        .legs
        .iter()
        .find(|l| l.id == "l2")
        .expect("l2 in roster");
    assert!(l2.brief_md.contains("UNSTEERED LANE"));
    assert!(!l2.base_commit.is_empty());
    assert!(l2.diff_preview.contains("a1b2c3d4e5f6"));

    app.switch_view(ViewId::Feed);
    app.feed_filter = FeedFilter::Surprises;
    let feed_frame = render_to_string(&mut app, 140, 36);
    assert!(
        feed_frame.contains("SURPRISE") && feed_frame.contains("l2"),
        "l2 unsteered surprise must render in Feed -> Surprises"
    );

    // Verify `r1` renders EXPORT VERIFIED and pressing `a` approves `r1` cleanly!
    app.switch_view(ViewId::Decisions);
    app.decision_tab = DecisionTab::Approvals;
    let r1_idx = app
        .snapshot
        .approvals
        .iter()
        .position(|a| a.id() == "r1")
        .expect("r1 in approvals");
    app.approval_idx = r1_idx;
    let r1_frame = render_to_string(&mut app, 140, 36);
    assert!(r1_frame.contains("EXPORT VERIFIED"));
    app.handle_key(key(KeyCode::Char('a')));
    assert!(
        app.anim.toasts.iter().any(|t| t.title == "Approved"),
        "approving r1 must succeed with export_report set"
    );
    assert_eq!(app.snapshot.approvals[r1_idx].state_label(), "approved");

    // Seed a release `r2` WITHOUT export_report and assert NO EXPORT REPORT renders!
    let mut ledger = Ledger::open(&demo.home).expect("open rw");
    ledger
        .append(
            "release.changed",
            "release",
            serde_json::json!({
                "id": "r2",
                "tree": hx_core::sha256_hex(b"tree-r2-missing-report"),
                "state": "staged",
                "chance": 0.65,
            }),
        )
        .expect("append r2");
    drop(ledger);

    app.refresh();
    let r2_idx = app
        .snapshot
        .approvals
        .iter()
        .position(|a| a.id() == "r2")
        .expect("r2 in approvals");
    app.approval_idx = r2_idx;
    let r2_frame = render_to_string(&mut app, 140, 36);
    assert!(
        r2_frame.contains("NO EXPORT REPORT"),
        "missing export_report must render NO EXPORT REPORT"
    );
    assert!(
        !r2_frame.contains("EXPORT VERIFIED"),
        "missing export_report must NOT render EXPORT VERIFIED"
    );
}

#[test]
fn embargo_wall_strips_verdicts_handles_open_series_and_hides_break_legs() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut ledger = Ledger::open(&demo.home).expect("open rw");

    // Attach a verdict to embargoed leg `l5` -> must STILL be hidden!
    let base_art = hx_core::sha256_hex(b"demo-base-artifact-v1");
    let cand_l5 = hx_core::sha256_hex(b"art-l5-embargoed");
    let jlock = hx_core::sha256_hex(b"demo-judge-lock-v1");
    ledger
        .append(
            "artifact.built",
            "bench",
            serde_json::json!({
                "hash": cand_l5, "commit": "a1b2c3d4e5f61005", "use": "candidate",
                "exact": true, "toolchain": "rustc", "flags": "-O3"
            }),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            serde_json::json!({
                "id": "s5", "use": "candidate", "question": "q5", "leg": "l5",
                "base": "b1", "base_artifact": base_art, "artifact": cand_l5,
                "evaluator_id": "eval-1", "protocol_version": 1, "judge_lock": jlock
            }),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            serde_json::json!({
                "id": "v5", "series": "s5", "outcome": "accepted",
                "mean": 0.99, "se": 0.01, "jobs_used": 4, "jobs": ["j1"],
                "plan": {}, "protocol_version": 1, "judge_lock": jlock,
                "origin": "measured", "rung": "local"
            }),
        )
        .unwrap();

    // Add leg `l6` on non-closed question `q6` with an open series lacking a decisive verdict -> embargoed!
    ledger
        .append(
            "question.created",
            "owner",
            serde_json::json!({
                "id": "q6", "kind": "build", "statement": "Open series blind check",
                "class": "private", "origin": "owner", "goal": "g1", "base": "b1",
                "card_allowance": 3
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            serde_json::json!({
                "id": "l6", "question": "q6", "purpose": "work", "family": "claude",
                "provider": "claude", "model": "claude-opus-4-6", "tool_version": "1.0",
                "base": "b1", "commit": "a1b2c3d4e5f60001"
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            serde_json::json!({
                "id": "l6", "state": "closed", "end_class": "DONE", "commit": "a1b2c3d4e5f61006"
            }),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            serde_json::json!({
                "id": "s6", "use": "candidate", "question": "q6", "leg": "l6",
                "base": "b1", "base_artifact": base_art, "artifact": cand_l5,
                "evaluator_id": "eval-1", "protocol_version": 1, "judge_lock": jlock
            }),
        )
        .unwrap();

    // Add a `break` question leg `l7` -> must be filtered out of Fleet Roster!
    ledger
        .append(
            "question.created",
            "owner",
            serde_json::json!({
                "id": "q7", "kind": "break", "statement": "Break attempt secret",
                "class": "private", "origin": "owner", "goal": "g1", "base": "b1",
                "card_allowance": 3
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            serde_json::json!({
                "id": "l7", "question": "q7", "purpose": "work", "family": "gpt",
                "provider": "codex", "model": "gpt-5.3-codex", "tool_version": "1.0",
                "base": "b1", "commit": "a1b2c3d4e5f60001"
            }),
        )
        .unwrap();
    drop(ledger);

    let mut app = App::new(demo.home.clone(), true);
    assert!(
        !app.snapshot.legs.iter().any(|l| l.id == "l7"),
        "break legs must be filtered out of Fleet Roster"
    );

    let l5 = app.snapshot.legs.iter().find(|l| l.id == "l5").unwrap();
    assert!(l5.embargoed);
    assert!(l5.verdicts.is_empty());
    assert!(l5.latest_delta.is_none());

    let l6 = app.snapshot.legs.iter().find(|l| l.id == "l6").unwrap();
    assert!(
        l6.embargoed,
        "leg with open series lacking decisive verdict on non-closed question must be embargoed"
    );
    assert!(l6.verdicts.is_empty());

    // Render l5 Verdicts tab and confirm `[EMBARGOED]` is shown and `+0.99` never leaks!
    app.switch_view(ViewId::Legs);
    app.leg_idx = app.snapshot.legs.iter().position(|l| l.id == "l5").unwrap();
    app.debrief_tab = hx_tui::app::DebriefTab::Verdicts;
    let frame = render_to_string(&mut app, 140, 36);
    assert!(frame.contains("[EMBARGOED]"));
    assert!(!frame.contains("+0.99"));
}

#[test]
fn release_and_repeat_key_events_do_not_double_fire() {
    use crossterm::event::KeyEventKind;

    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);
    app.switch_view(ViewId::Decisions);
    app.decision_tab = DecisionTab::BlindRate;
    let initial_pairs = app.snapshot.blind_pairs.len();

    let mut rel = key(KeyCode::Char('1'));
    rel.kind = KeyEventKind::Release;
    app.handle_key(rel);
    assert_eq!(app.snapshot.blind_pairs.len(), initial_pairs);

    let mut rep = key(KeyCode::Char('1'));
    rep.kind = KeyEventKind::Repeat;
    app.handle_key(rep);
    assert_eq!(app.snapshot.blind_pairs.len(), initial_pairs);

    // Navigation repeat must still work in Feed.
    app.switch_view(ViewId::Feed);
    let mut down_rep = key(KeyCode::Down);
    down_rep.kind = KeyEventKind::Repeat;
    app.handle_key(down_rep);
    assert_eq!(app.feed_idx, 1);
}

#[test]
fn transient_read_error_preserves_last_good_snapshot() {
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);
    assert!(app.snapshot.initialized);
    let orig_legs = app.snapshot.legs.len();
    assert!(orig_legs > 0);

    // Simulate transient read failure while a live supervisor holds the lock and view.sqlite is
    // momentarily absent/unreadable (events.jsonl still exists).
    let _sup_lock =
        hx_bench::supervisor::SupervisorLock::acquire(&demo.home).expect("acquire supervisor lock");
    std::fs::remove_file(demo.home.join("ledger").join("view.sqlite")).expect("remove view.sqlite");
    app.refresh();

    assert!(
        app.snapshot.initialized,
        "transient read error must NOT flip initialized home back to Onboarding"
    );
    assert_eq!(
        app.snapshot.legs.len(),
        orig_legs,
        "last good snapshot data must be preserved"
    );
    assert!(
        app.anim.toasts.iter().any(|t| t.title == "Refresh Warning"),
        "warning toast must be emitted on transient read failure"
    );
}

#[test]
fn tiny_viewport_40x12_utf8_safety_and_leg_row_two_line_hitbox() {
    // Multi-byte UTF-8 char-safe truncation & tail window.
    let s = "日本語🚀テストabcdef";
    assert_eq!(hx_tui::theme::take_chars(s, 4), "日本語🚀");
    assert_eq!(hx_tui::theme::tail_window(s, 5), "…cdef");

    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);

    // Render all 6 views at tiny 40x12 without panics and verify all 6 nav tabs have width > 0!
    for v in ViewId::ALL {
        app.switch_view(v);
        let _ = render_to_string(&mut app, 40, 12);
        for tab in ViewId::ALL {
            let hit = app
                .hitboxes
                .iter()
                .find(|(_, t)| *t == hx_tui::app::ClickTarget::NavTab(tab));
            assert!(
                hit.is_some_and(|(r, _)| r.width > 0),
                "nav tab {tab:?} must have non-zero hitbox at 40x12"
            );
        }
    }

    // Verify 2-line LegRow hitbox height == 2 when inner height >= 14.
    app.switch_view(ViewId::Legs);
    let _ = render_to_string(&mut app, 120, 32);
    let leg_hit = app
        .hitboxes
        .iter()
        .find(|(_, t)| *t == hx_tui::app::ClickTarget::LegRow(0))
        .expect("LegRow(0) hitbox registered");
    assert_eq!(
        leg_hit.0.height, 2,
        "2-line LegRow must have hitbox height 2"
    );
}

#[test]
fn uninitialized_and_zero_goal_guards_composer_chords_and_scrolling() {
    // 1. Uninitialized home blocks mutating palette commands and never creates ledger/.
    let empty = TempDir::new().expect("tempdir");
    let mut app_empty = App::new(empty.path().to_path_buf(), false);
    app_empty.handle_key(ctrl('p'));
    type_str(&mut app_empty, "lease");
    app_empty.handle_key(key(KeyCode::Enter));
    assert!(
        !empty.path().join("ledger").exists(),
        "mutating command on uninitialized home must NOT create ledger/"
    );
    assert!(app_empty
        .anim
        .toasts
        .iter()
        .any(|t| t.title == "Not Initialized"));

    // 2. Initialized 0-goal ledger emits No Active Goal toast on i/e/m/R.
    let zero_goal_dir = TempDir::new().expect("tempdir");
    {
        let mut l = Ledger::open(zero_goal_dir.path()).expect("open");
        l.append(
            "heartbeat.sent",
            "supervisor",
            serde_json::json!({"state": "idle"}),
        )
        .unwrap();
    }
    let mut app_zg = App::new(zero_goal_dir.path().to_path_buf(), true);
    app_zg.switch_view(ViewId::Strategist);
    for ch in ['i', 'e', 'm', 'R'] {
        app_zg.anim.toasts.clear();
        app_zg.handle_key(key(KeyCode::Char(ch)));
        assert!(
            app_zg
                .anim
                .toasts
                .iter()
                .any(|t| t.title == "No Active Goal"),
            "key '{ch}' on 0-goal ledger must emit No Active Goal toast"
        );
    }

    // 3. Composer rejects Ctrl/Alt chords, supports Ctrl+W and Ctrl+U, and Command Palette scrolls.
    let demo = DemoWorkspace::create().expect("seed demo");
    let mut app = App::new(demo.home.clone(), true);
    app.handle_key(ctrl('p'));
    type_str(&mut app, "hello world");
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
    app.handle_key(ctrl('a'));
    if let InputMode::CommandPalette { ref query, .. } = app.input_mode {
        assert_eq!(
            query, "hello world",
            "Alt/Ctrl chords must not leak into input"
        );
    }
    app.handle_key(ctrl('w'));
    if let InputMode::CommandPalette { ref query, .. } = app.input_mode {
        assert_eq!(query, "hello ", "Ctrl+W must delete last word");
    }
    app.handle_key(ctrl('u'));
    if let InputMode::CommandPalette { ref query, .. } = app.input_mode {
        assert!(query.is_empty(), "Ctrl+U must clear input");
    }

    // Navigate Command Palette down to last command (Quit) at 80x24 and verify it renders visible!
    app.handle_key(key(KeyCode::End));
    let pal_frame = render_to_string(&mut app, 80, 24);
    assert!(
        pal_frame.contains("Quit Mission Control"),
        "Command Palette must scroll selected item into view at 80x24"
    );
    app.handle_key(key(KeyCode::Esc));

    // 4. Mouse wheel scrolling works across views and strategist_scroll clamps cleanly.
    app.switch_view(ViewId::Feed);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 10,
        row: 10,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.feed_idx, 1);

    app.switch_view(ViewId::Strategist);
    let _ = render_to_string(&mut app, 120, 30);
    app.handle_key(key(KeyCode::End));
    let max_s = app.strategist_max_scroll;
    app.handle_key(key(KeyCode::PageDown));
    assert_eq!(
        app.strategist_scroll, max_s,
        "strategist_scroll must clamp to max"
    );
}

#[test]
fn multi_slot_pools_and_routing_rules_render_cleanly_at_80x24_and_140x40() {
    let demo = DemoWorkspace::create().expect("seed demo workspace");
    let mut app = App::new(demo.home.clone(), true);
    for _ in 0..45 {
        app.tick(1.0 / 30.0);
    }

    assert_eq!(app.snapshot.slots.len(), 4);
    assert_eq!(app.snapshot.routing_rules.len(), 1);
    assert_eq!(app.snapshot.fleet_config.max_total_legs, 3);

    for &(w, h) in &[(80, 24), (140, 40)] {
        // [1] Cockpit Quota Pacing renders all 4 slots + AUTO-BALANCE + FLEET: 1/3
        app.switch_view(ViewId::Cockpit);
        let cockpit = render_to_string(&mut app, w, h);
        for slot_id in ["claude:1", "claude:2", "codex:main", "agy:main"] {
            assert!(
                cockpit.contains(slot_id),
                "Cockpit missing slot '{slot_id}' at {w}x{h}:\n{cockpit}"
            );
        }
        assert!(
            cockpit.contains("AUTO-BALANCE"),
            "Cockpit missing AUTO-BALANCE footer at {w}x{h}:\n{cockpit}"
        );
        assert!(
            cockpit.contains("FLEET: 1/3"),
            "Cockpit missing FLEET: 1/3 at {w}x{h}:\n{cockpit}"
        );

        // [6] System Subscription Pools & Smart Routing renders all 4 slots + default badge + rule
        app.switch_view(ViewId::System);
        let system = render_to_string(&mut app, w, h);
        assert!(
            system.contains("SUBSCRIPTION POOLS"),
            "System missing SUBSCRIPTION POOLS at {w}x{h}:\n{system}"
        );
        assert!(
            system.contains("FLEET 1/3"),
            "System missing FLEET 1/3 pill at {w}x{h}:\n{system}"
        );
        for slot_id in ["claude:1", "claude:2", "codex:main", "agy:main"] {
            assert!(
                system.contains(slot_id),
                "System missing slot '{slot_id}' at {w}x{h}:\n{system}"
            );
        }
        assert!(
            system.contains("SMART ROUTING"),
            "System missing SMART ROUTING card at {w}x{h}:\n{system}"
        );
        assert!(
            system.contains("Usage Auto-Balance (default)"),
            "System missing Usage Auto-Balance (default) badge at {w}x{h}:\n{system}"
        );
        assert!(
            system.contains("measure-design") && system.contains("claude:1"),
            "System missing seeded measure-design -> claude:1 rule at {w}x{h}:\n{system}"
        );

        // Help Overlay fits unclipped at 80x24 and 140x40
        app.input_mode = InputMode::HelpOverlay;
        let help = render_to_string(&mut app, w, h);
        assert!(help.contains("[/] Cap"), "Help missing [/] Cap at {w}x{h}");
        assert!(
            help.contains("+/- Fleet"),
            "Help missing +/- Fleet at {w}x{h}"
        );
        app.input_mode = InputMode::Normal;
    }
}

#[test]
fn interactive_slot_slider_toggle_fleet_dial_and_lock_guard_persist_to_ledger() {
    let demo = DemoWorkspace::create().expect("seed demo workspace");
    let mut app = App::new(demo.home.clone(), true);
    app.switch_view(ViewId::System);

    // Render to register clickable SlotRow hitboxes; slots are sorted alphabetically:
    // 0: agy:main (80%), 1: claude:1 (85%), 2: claude:2 (60%), 3: codex:main (90%).
    let _ = render_to_string(&mut app, 140, 40);
    let claude2_idx = app
        .snapshot
        .slots
        .iter()
        .position(|s| s.slot.slot_id == "claude:2")
        .expect("claude:2 present");
    let claude2_rect = app
        .hitboxes
        .iter()
        .find_map(|(r, t)| (*t == hx_tui::app::ClickTarget::SlotRow(claude2_idx)).then_some(*r))
        .expect("SlotRow hitbox registered for claude:2");

    // Click claude:2 row via mouse!
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: claude2_rect.x + 2,
        row: claude2_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.slot_idx, claude2_idx);
    assert!((app.snapshot.slots[claude2_idx].slot.share_pct - 60.0).abs() < 1e-6);

    // Dial share_pct up (+5% -> 65%) with `]` and down twice (-10% -> 55%) with `[`.
    app.handle_key(key(KeyCode::Char(']')));
    assert!((app.snapshot.slots[claude2_idx].slot.share_pct - 65.0).abs() < 1e-6);
    assert!(app.anim.toasts.iter().any(|t| t.title == "Slot Quota Cap"));

    app.handle_key(key(KeyCode::Char('[')));
    app.handle_key(key(KeyCode::Char('[')));
    assert!((app.snapshot.slots[claude2_idx].slot.share_pct - 55.0).abs() < 1e-6);

    // Advance spring animation so spring target tracks 0.55 cleanly.
    for _ in 0..60 {
        app.tick(1.0 / 30.0);
    }
    let spring_val = app.anim.spring_value("slot_share:claude:2", 0.0);
    assert!(
        (spring_val - 0.55).abs() < 1e-2,
        "slot_share spring must converge to 0.55, got {spring_val}"
    );

    // Toggle claude:2 disabled via Space (must NOT trigger demo tick while in System!).
    let ticks_before = app.demo_tick_count;
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.demo_tick_count, ticks_before);
    assert!(!app.snapshot.slots[claude2_idx].slot.enabled);
    let sys_frame = render_to_string(&mut app, 140, 40);
    assert!(sys_frame.contains("OFF"), "disabled slot shows OFF pill");

    // Dial fleet max_total_legs up (+1 -> 4), up (+1 -> 5), down (-1 -> 4) via `+`/`-`.
    assert_eq!(app.snapshot.fleet_config.max_total_legs, 3);
    app.handle_key(key(KeyCode::Char('+')));
    assert_eq!(app.snapshot.fleet_config.max_total_legs, 4);
    app.handle_key(key(KeyCode::Char('+')));
    assert_eq!(app.snapshot.fleet_config.max_total_legs, 5);
    app.handle_key(key(KeyCode::Char('-')));
    assert_eq!(app.snapshot.fleet_config.max_total_legs, 4);

    // Also verify Command Palette `fleet_up` works!
    app.handle_key(ctrl('p'));
    type_str(&mut app, "fleet_up");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.snapshot.fleet_config.max_total_legs, 5);

    // Verify persistence across refresh and fresh App reload (read-only Ledger::open_read_only!).
    app.refresh();
    let fresh = App::new(demo.home.clone(), true);
    let fresh_c2 = fresh
        .snapshot
        .slots
        .iter()
        .find(|s| s.slot.slot_id == "claude:2")
        .expect("claude:2 persisted");
    assert!((fresh_c2.slot.share_pct - 55.0).abs() < 1e-6);
    assert!(!fresh_c2.slot.enabled);
    assert_eq!(fresh.snapshot.fleet_config.max_total_legs, 5);

    // Verify SupervisorLock guards all 3 new actions while a live supervisor holds the lock.
    let _sup_lock =
        hx_bench::supervisor::SupervisorLock::acquire(&demo.home).expect("acquire lock");
    assert!(hx_tui::actions::action_set_slot_share_pct(&demo.home, "claude:2", 70.0).is_err());
    assert!(hx_tui::actions::action_toggle_slot_enabled(&demo.home, "claude:2", true).is_err());
    assert!(hx_tui::actions::action_set_fleet_max_legs(&demo.home, 6).is_err());
}

#[test]
fn strategist_route_proposal_accept_creates_live_routing_rule_in_system() {
    let demo = DemoWorkspace::create().expect("seed demo workspace");
    let mut app = App::new(demo.home.clone(), true);

    assert_eq!(app.snapshot.routing_rules.len(), 1);
    let initial_props = app.snapshot.waiting_proposals.len();

    // 1. Go to [4] Strategist and issue a routing instruction.
    app.switch_view(ViewId::Strategist);
    app.handle_key(key(KeyCode::Char('i')));
    assert!(matches!(
        app.input_mode,
        InputMode::StrategistCompose { .. }
    ));
    type_str(&mut app, "Route build tasks to use codex");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.snapshot.waiting_proposals.len(), initial_props + 1);

    // 2. Switch to [3] Decisions -> Proposals and select the newly staged `route` proposal.
    app.switch_view(ViewId::Decisions);
    app.decision_tab = DecisionTab::Proposals;
    let route_idx = app
        .snapshot
        .waiting_proposals
        .iter()
        .position(|p| p.action == "route")
        .expect("route proposal staged in waiting_proposals");
    app.proposal_idx = route_idx;

    let dec_frame = render_to_string(&mut app, 140, 40);
    assert!(
        dec_frame.contains("ROUTE"),
        "Decisions must render ROUTE badge:\n{dec_frame}"
    );
    assert!(
        dec_frame.contains("build -> codex:main [auto]"),
        "Decisions must render route target summary:\n{dec_frame}"
    );

    // 3. Press `a` to accept the route proposal -> creates live RoutingRule immediately!
    app.handle_key(key(KeyCode::Char('a')));
    assert_eq!(app.snapshot.waiting_proposals.len(), initial_props);
    assert_eq!(app.snapshot.routing_rules.len(), 2);
    assert!(
        app.snapshot.routing_rules.iter().any(|r| {
            r.question_kind == "build" && r.preferred_slot.as_deref() == Some("codex:main")
        }),
        "new build -> codex:main routing rule must be loaded in snapshot"
    );

    // 4. Switch to [6] System, let toasts fade & springs settle, and verify the new routing rule
    //    renders cleanly at both 80x24 and 140x40!
    app.switch_view(ViewId::System);
    for _ in 0..160 {
        app.tick(1.0 / 30.0);
    }
    let sys_140 = render_to_string(&mut app, 140, 40);
    assert!(
        sys_140.contains("build -> codex:main [auto]"),
        "System 140x40 must show accepted routing rule:\n{sys_140}"
    );
    let sys_80 = render_to_string(&mut app, 80, 24);
    assert!(
        sys_80.contains("build→codex:main") || sys_80.contains("build -> codex:main"),
        "System 80x24 must show accepted routing rule:\n{sys_80}"
    );

    // 5. Verify ledger persistence directly via read-only Ledger::open_read_only.
    let ledger = Ledger::open_read_only(&demo.home).expect("open read-only");
    let rules = hx_core::list_routing_rules(&ledger).expect("list routing rules");
    assert_eq!(rules.len(), 2);
    assert!(rules
        .iter()
        .any(|r| r.question_kind == "build" && r.preferred_slot.as_deref() == Some("codex:main")));
}
