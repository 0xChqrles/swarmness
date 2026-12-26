//! The System screen: what it says is what the ledger holds, and nothing is written before Enter.

use std::path::Path;

use chrono::{Duration, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use hx_bench::supervisor::SupervisorLock;
use hx_core::{
    list_routing_rules, sha256_hex, upsert_provider_slot, upsert_routing_rule, Ledger,
    ProviderSlot, RouteFallback, RoutingRule,
};
use hx_tui::actions::{self, Act};
use hx_tui::app::{App, Intent, View};
use hx_tui::demo::DemoWorkspace;
use hx_tui::ui;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use serde_json::json;
use tempfile::TempDir;

const SIZES: [(u16, u16); 5] = [(160, 48), (120, 36), (80, 24), (60, 20), (40, 12)];
const WIDE: (u16, u16) = (160, 48);
const PAGES: [&str; 7] = [
    "Lease",
    "Work",
    "Plans",
    "Legs at once",
    "Measuring",
    "Strategist",
    "Checks",
];

fn draw(app: &mut App, (w, h): (u16, u16)) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    terminal.draw(|f| ui::render(f, app)).expect("draw");
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    for (hit, intent) in app.hits() {
        let inside = hit.right() <= w && hit.bottom() <= h;
        assert!(inside, "{intent:?} at {hit:?} leaves {w}x{h}");
    }
    out
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn keys(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// The Enter that records an armed act.
fn enter(app: &mut App) {
    app.tick(0.2);
    press(app, KeyCode::Enter);
}

/// A click, after which the pointer leaves: what is under it is lifted too.
fn click(app: &mut App, at: Rect) {
    let click = MouseEventKind::Down(MouseButton::Left);
    for (kind, column, row) in [(click, at.x + 1, at.y), (MouseEventKind::Moved, 0, 0)] {
        app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }
}

fn place(app: &App, intent: &Intent) -> Rect {
    let hit = app.hits().iter().find(|(_, i)| i == intent);
    hit.unwrap_or_else(|| panic!("{intent:?} is not on screen"))
        .0
}

/// Moves to the row that starts with `title`, and opens it or gets it ready.
fn open(app: &mut App, title: &str) {
    choose(app, title);
    app.tick(0.7);
    press(app, KeyCode::Enter);
}

fn choose(app: &mut App, title: &str) {
    press(app, KeyCode::Home);
    for _ in 0..60 {
        if chosen(app).trim_start().starts_with(title) {
            return;
        }
        press(app, KeyCode::Down);
    }
    panic!("no row {title}\n{}", draw(app, WIDE));
}

/// The row that is lifted off the background.
fn chosen(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(WIDE.0, WIDE.1)).expect("terminal");
    terminal.draw(|f| ui::render(f, app)).expect("draw");
    let buf = terminal.backend().buffer();
    let lifted = |y: &u16| (0..WIDE.0).any(|x| buf[(x, *y)].bg == hx_tui::theme::LIFT);
    let row = (0..WIDE.1).find(lifted);
    let cells = row.map(|y| (0..WIDE.0).map(move |x| buf[(x, y)].symbol()).collect());
    cells.unwrap_or_default()
}

fn line(out: &str, words: &str) -> String {
    let found = out.lines().find(|l| l.contains(words));
    found
        .unwrap_or_else(|| panic!("no {words}\n{out}"))
        .to_string()
}

fn system(demo: &DemoWorkspace) -> App {
    let mut app = App::inline(demo.home.clone(), true);
    app.go(View::System);
    app.tick(0.2);
    app
}

fn events(home: &Path) -> Vec<u8> {
    std::fs::read(home.join("ledger").join("events.jsonl")).expect("events")
}

fn share(app: &App, id: &str) -> f64 {
    slot(app, id).slot.share_pct
}

fn slot<'a>(app: &'a App, id: &str) -> &'a hx_tui::data::Slot {
    let found = app.snap.slots.iter().find(|s| s.slot.slot_id == id);
    found.unwrap_or_else(|| panic!("no slot {id}"))
}

fn armed(app: &App) -> Option<&Act> {
    app.armed.as_ref().map(|a| &a.act)
}

fn write(home: &Path, work: impl FnOnce(&mut Ledger)) {
    let mut ledger = Ledger::open(home).expect("ledger");
    work(&mut ledger);
}

fn sample(ledger: &mut Ledger, slot: &str, window: &str, used: f64, resets_in: Duration) {
    let at = (Utc::now() + resets_in).to_rfc3339();
    ledger
        .append(
            "quota.sampled",
            "runner",
            json!({"provider": slot, "window": window, "used": used, "resets_at": at,
                   "source": "test", "plannable": true}),
        )
        .expect("sample");
}

fn attest(ledger: &mut Ledger, slot: &str) {
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": slot, "subject": "overflow", "value": "off"}),
        )
        .expect("attest");
}

/// A home with far more of everything than fits, and with long and wide words.
fn crowd(home: &Path) {
    write(home, |l| {
        for i in 0..32 {
            let id = format!("claude:seat-{i:02}");
            let mut s = ProviderSlot::new(&id, "claude").expect("slot");
            s.model = Some("とても長い名前のモデル with-a-very-long-suffix".to_string());
            s.share_pct = [100.0, 0.0, 37.0, 60.0][i % 4];
            s.enabled = i % 5 != 4;
            upsert_provider_slot(l, &s, "owner").expect("slot");
            if i % 3 != 1 {
                attest(l, &id);
            }
            if i % 7 != 0 {
                let reset = Duration::hours(if i % 6 == 3 { -2 } else { 2 });
                sample(l, &id, "five_hour", 0.65, reset);
                sample(l, &id, "seven_day", 0.12, reset);
            }
            let rule = RoutingRule {
                rule_id: format!("rr-{i:02}"),
                goal: None,
                question_kind: "build".to_string(),
                tag: Some(format!("tag{i}")),
                preferred_slot: Some(id),
                preferred_family: None,
                preferred_model: None,
                fallback: RouteFallback::Wait,
                enabled: i % 3 != 2,
                note: Some("理由はとても長い文章です and it goes on for a while".to_string()),
            };
            upsert_routing_rule(l, &rule, "owner").expect("rule");
        }
        for i in 2..34 {
            let artifact = sha256_hex(format!("artifact {i}").as_bytes());
            let commit = format!("c{i:015}");
            l.append(
                "artifact.built",
                "bench",
                json!({"hash": artifact, "commit": commit, "use": "candidate", "exact": true,
                       "toolchain": "x", "flags": ""}),
            )
            .expect("artifact");
            l.append(
                "base.changed",
                "bench",
                json!({"id": format!("b{i}"), "commit": commit, "artifact": artifact,
                       "origin": "ours", "lineage": "main", "parent": format!("b{}", i - 1),
                       "pieces": ["p1"], "class": "private"}),
            )
            .expect("base");
        }
    });
}

/// A harness that holds the lock, so that nothing but what a test changes keeps legs back.
fn running(demo: &DemoWorkspace) -> SupervisorLock {
    SupervisorLock::acquire(&demo.home).expect("lock")
}

fn bare() -> TempDir {
    let dir = TempDir::new().expect("dir");
    write(dir.path(), |l| {
        l.append("heartbeat.sent", "supervisor", json!({"state": "idle"}))
            .expect("event");
    });
    dir
}

#[test]
fn every_page_draws_at_every_size_and_keeps_the_chosen_row_in_sight() {
    let bare = bare();
    let demo = DemoWorkspace::create().expect("demo");
    let full = DemoWorkspace::create().expect("demo");
    crowd(&full.home);
    for home in [bare.path(), &demo.home, &full.home] {
        let before = events(home);
        let mut app = App::inline(home.to_path_buf(), false);
        app.go(View::System);
        for title in PAGES {
            open(&mut app, title);
            for size in SIZES {
                press(&mut app, KeyCode::Home);
                for step in 0..34 {
                    let out = draw(&mut app, size);
                    assert!(!out.contains("NaN") && !out.contains("inf"), "{out}");
                    if let Some(id) = ui::focused_id(&app) {
                        let row = Intent::Select(id.clone());
                        let seen = app.hits().iter().any(|(_, i)| *i == row);
                        assert!(seen, "{id} is out of sight at {size:?}\n{out}");
                    }
                    // One page further, and back.
                    if step % 8 == 0 && matches!(title, "Plans" | "Checks") {
                        app.tick(0.7);
                        press(&mut app, KeyCode::Enter);
                        draw(&mut app, size);
                        press(&mut app, KeyCode::Esc);
                    }
                    press(&mut app, KeyCode::Down);
                }
            }
            press(&mut app, KeyCode::Esc);
        }
        assert_eq!(armed(&app), None);
        assert_eq!(before, events(home), "looking never writes");
    }
}

#[test]
fn the_first_page_is_one_sentence_and_seven_rows() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    for size in SIZES {
        let out = draw(&mut app, size);
        let read = out.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(read.contains("No hx command starts it yet."), "{out}");
        for title in PAGES {
            assert!(out.contains(title), "{title} missing at {size:?}\n{out}");
        }
    }
    let out = draw(&mut app, WIDE);
    let body: Vec<&str> = out.lines().skip(1).take(46).collect();
    let words = body.join(" ").split_whitespace().count();
    assert!(words <= 50, "{words} words\n{out}");
    assert!(line(&out, "Plans").contains("2 of 4 are ready"));
    assert!(line(&out, "Checks").contains("21 of 25 confirmed"));
}

#[test]
fn the_sentence_names_what_holds_the_swarm_and_the_way_out() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    let lock = running(&demo);
    app.refresh();
    let out = draw(&mut app, WIDE);
    assert!(out.contains("The swarm can work."), "{out}");
    assert!(line(&out, "Work  ").contains("new legs may start"));
    drop(lock);

    app.perform(Act::Pause);
    let lock = running(&demo);
    app.refresh();
    let out = draw(&mut app, WIDE);
    assert!(out.contains("You paused the swarm. Resume it under Work."));
    assert!(line(&out, "Work  ").contains("paused"), "{out}");
    drop(lock);

    app.perform(Act::Resume);
    app.perform(Act::EndLease);
    let lock = running(&demo);
    app.refresh();
    let out = draw(&mut app, WIDE);
    assert!(out.contains("Renew the lease below."), "{out}");
    drop(lock);

    app.perform(Act::Lease { hours: 4 });
    for slot in ["agy:main", "claude:2"] {
        let slot = slot.to_string();
        app.perform(Act::SlotOn { slot, on: false });
    }
    let _lock = running(&demo);
    app.refresh();
    let out = draw(&mut app, WIDE);
    assert!(out.contains("Every plan rests until"), "{out}");
    assert!(out.contains("0 of 4 are ready"), "{out}");
}

#[test]
fn an_empty_ledger_says_unknown_and_never_zero_or_free() {
    let bare = bare();
    let mut app = App::inline(bare.path().to_path_buf(), false);
    app.go(View::System);
    let out = draw(&mut app, WIDE);
    for words in ["none", "nothing measured yet", "no goal yet", "0 of 25"] {
        assert!(out.contains(words), "{words} missing\n{out}");
    }
    open(&mut app, "Plans");
    let out = draw(&mut app, WIDE);
    assert!(!out.contains("free"), "{out}");
}

#[test]
fn moving_never_writes_and_never_arms() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    let before = events(&demo.home);
    for title in PAGES {
        open(&mut app, title);
        use KeyCode::*;
        for code in [Down, PageDown, End, Up, PageUp, Home] {
            press(&mut app, code);
            assert_eq!(armed(&app), None, "{code:?} armed something in {title}");
        }
        // No letter does anything here that it does not do everywhere.
        keys(&mut app, "epoEDR +-");
        assert_eq!(armed(&app), None);
        assert_eq!(app.view, View::System);
        press(&mut app, Esc);
    }
    assert_eq!(before, events(&demo.home));
}

#[test]
fn work_pauses_drains_and_resumes_and_a_stop_is_cleared_with_its_own_question() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    let controls = |app: &App| app.snap.status.as_ref().expect("status").controls.clone();
    open(&mut app, "Work");
    open(&mut app, "Pause");
    assert_eq!(armed(&app), Some(&Act::Pause));
    assert!(!controls(&app).paused, "one Enter must not pause");
    app.tick(0.7);
    enter(&mut app);
    assert!(controls(&app).paused);

    // Asked for from the palette or the command line, it is said and ended here.
    app.perform(Act::Drain);
    assert!(controls(&app).draining);

    open(&mut app, "Resume");
    app.tick(0.7);
    enter(&mut app);
    assert!(!controls(&app).paused && !controls(&app).draining);

    app.perform(Act::Pause);
    keys(&mut app, "Sy");
    assert!(demo.home.join("STOP").exists());
    // Resuming would remove the stop as well, so it is not offered as a resume.
    let out = draw(&mut app, WIDE);
    assert!(!out.contains("Resume"), "{out}");
    open(&mut app, "Clear the stop");
    assert_eq!(armed(&app), None);
    assert!(demo.home.join("STOP").exists(), "it asks first");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    (0..8).for_each(|_| app.tick(1.0));
    for size in SIZES {
        let out = draw(&mut app, size);
        assert!(out.contains("Everything is stopped. S clears it."), "{out}");
        assert!(out.contains("clear the stop"), "{size:?}\n{out}");
    }
    keys(&mut app, "S");
    app.tick(0.7);
    keys(&mut app, "y");
    assert!(!controls(&app).stop_file_present && !demo.home.join("STOP").exists());
    assert!(!controls(&app).paused, "clearing the stop clears the pause");
}

#[test]
fn the_lease_is_chosen_then_recorded_and_can_be_ended() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    let left = |app: &App| {
        let c = &app.snap.status.as_ref().expect("status").controls;
        c.lease_remaining_secs.unwrap_or(0)
    };
    open(&mut app, "Lease");
    choose(&mut app, "New lease");
    press(&mut app, KeyCode::Right);
    assert_eq!(armed(&app), Some(&Act::Lease { hours: 24 }));
    assert!(left(&app) < 13 * 3600, "choosing is not recording");
    enter(&mut app);
    assert!(left(&app) > 23 * 3600);

    // A new lease replaces the old one: a shorter one takes hours away, and says so.
    for _ in 0..9 {
        press(&mut app, KeyCode::Left);
        app.tick(0.05);
    }
    assert_eq!(armed(&app), Some(&Act::Lease { hours: 2 }));
    for size in SIZES {
        assert!(draw(&mut app, size).contains("cut to"), "{size:?}");
    }
    press(&mut app, KeyCode::Esc);
    assert!(left(&app) > 23 * 3600);

    open(&mut app, "End it now");
    assert_eq!(armed(&app), Some(&Act::EndLease));
    app.tick(0.7);
    enter(&mut app);
    assert_eq!(left(&app), 0);
    let out = draw(&mut app, WIDE);
    assert!(out.contains("There is no lease") && !out.contains("End it now"));
}

#[test]
fn reading_changes_nothing_and_a_held_ledger_refuses_every_change() {
    let demo = DemoWorkspace::create().expect("demo");
    let before = events(&demo.home);
    let _lock = SupervisorLock::acquire(&demo.home).expect("lock");

    let mut app = system(&demo);
    app.refresh();
    draw(&mut app, (160, 48));
    assert!(app.snap.initialized && !app.snap.legs.is_empty() && app.stale.is_none());
    let torn = demo.home.join("ledger").join("torn");
    let is_torn = |p: &Path| std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_some());
    assert!(!is_torn(&torn), "a read must not leave fragments");

    // The holder never answers, so each of these waits for its full time: all at once.
    let slot = || "claude:2".to_string();
    std::thread::scope(|s| {
        for act in [
            Act::SlotShare {
                slot: slot(),
                pct: 70.0,
            },
            Act::SlotOn {
                slot: slot(),
                on: false,
            },
            Act::Fleet { max: 6 },
            Act::Lease { hours: 4 },
        ] {
            let home = &demo.home;
            s.spawn(move || {
                let answer = actions::run(home, true, &act);
                assert!(answer.is_err(), "{act:?} went around the lock: {answer:?}");
            });
        }
    });
    assert_eq!(before, events(&demo.home), "one writer only");
}

#[test]
fn limit_switch_and_legs_are_dialled_then_recorded() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    open(&mut app, "Plans");
    draw(&mut app, WIDE);
    let row = place(&app, &Intent::Select("claude:2".to_string()));
    click(&mut app, row);
    click(&mut app, row);
    let out = draw(&mut app, WIDE);
    assert!(
        out.contains("claude:2 is free."),
        "a second click opens\n{out}"
    );
    assert_eq!(ui::focused_id(&app).as_deref(), Some("claude:2"));

    let dial = |pct| Act::SlotShare {
        slot: "claude:2".to_string(),
        pct,
    };
    // By mouse and by key alike.
    let arrow = place(&app, &Intent::Press(KeyCode::Right));
    click(&mut app, arrow);
    assert_eq!(armed(&app), Some(&dial(65.0)));
    assert_eq!(share(&app, "claude:2"), 60.0, "dialling is not recording");
    assert!(draw(&mut app, WIDE).contains("‹ 65 % ›"));
    enter(&mut app);
    assert_eq!(share(&app, "claude:2"), 65.0);

    // Back on the recorded value there is nothing to record.
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Right);
    assert_eq!(armed(&app), None);
    // At the end of the scale the choice holds.
    for _ in 0..30 {
        press(&mut app, KeyCode::Right);
        app.tick(0.05);
    }
    assert_eq!(armed(&app), Some(&dial(100.0)));
    press(&mut app, KeyCode::Esc);

    open(&mut app, "Turn it off");
    assert!(slot(&app, "claude:2").slot.enabled);
    app.tick(0.7);
    enter(&mut app);
    assert!(!slot(&app, "claude:2").slot.enabled);
    assert!(draw(&mut app, WIDE).contains("claude:2 is off."));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);

    open(&mut app, "Legs at once");
    for _ in 0..30 {
        press(&mut app, KeyCode::Right);
        app.tick(0.05);
    }
    assert_eq!(armed(&app), Some(&Act::Fleet { max: 16 }));
    for _ in 0..12 {
        press(&mut app, KeyCode::Left);
    }
    assert_eq!(app.snap.fleet.max_total_legs, 3);
    enter(&mut app);
    assert_eq!(app.snap.fleet.max_total_legs, 4);
    for _ in 0..20 {
        press(&mut app, KeyCode::Left);
        app.tick(0.05);
    }
    assert_eq!(armed(&app), Some(&Act::Fleet { max: 1 }));
}

#[test]
fn a_fleet_above_the_top_never_turns_against_the_key() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    app.snap.fleet.max_total_legs = 20;
    open(&mut app, "Legs at once");
    press(&mut app, KeyCode::Right);
    assert_eq!(armed(&app), None);
    press(&mut app, KeyCode::Left);
    assert_eq!(armed(&app), Some(&Act::Fleet { max: 19 }));
}

#[test]
fn an_accepted_route_becomes_a_rule_on_screen() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    let goal = app.snap.goal.as_ref().expect("goal").id.clone();
    let staged = |app: &App| {
        let list = &app.snap.proposals;
        list.iter().filter(|p| p.state == "staged").count()
    };
    let before = staged(&app);
    app.perform(Act::Talk {
        goal,
        provider: "claude".to_string(),
        text: "Route build tasks to use codex".to_string(),
    });
    assert_eq!(staged(&app), before + 1);
    let route = app
        .snap
        .proposals
        .iter()
        .find(|p| p.state == "staged" && p.action == "route")
        .expect("a route is staged")
        .clone();
    let title = hx_tui::ui::decide::proposal_title(&app.snap, &route);
    assert_eq!(title, "Send “build” questions to codex:main");
    app.arm(Act::AcceptProposal { id: route.id });
    enter(&mut app);
    assert_eq!(staged(&app), before);
    assert_eq!(app.snap.rules.len(), 2);

    open(&mut app, "Plans");
    open(&mut app, "Routing rules");
    for size in SIZES {
        let out = draw(&mut app, size);
        assert!(
            line(&out, "Build").contains("codex:main"),
            "{size:?}\n{out}"
        );
    }
    let ledger = Ledger::open_read_only(&demo.home).expect("read");
    let rules = list_routing_rules(&ledger).expect("rules");
    assert_eq!(rules.len(), 2);
    let is_new = |r: &RoutingRule| {
        r.question_kind == "build" && r.preferred_slot.as_deref() == Some("codex:main")
    };
    assert!(rules.iter().any(is_new));
}

#[test]
fn what_is_not_known_about_a_plan_is_said_and_never_drawn_as_free() {
    let demo = DemoWorkspace::create().expect("demo");
    write(&demo.home, |l| {
        for id in ["codex:a-new", "codex:b-old", "codex:c-full", "codex:d-bare"] {
            let mut s = ProviderSlot::new(id, "codex").expect("slot");
            s.share_pct = 50.0;
            upsert_provider_slot(l, &s, "owner").expect("slot");
        }
        for id in ["codex:a-new", "codex:b-old", "codex:c-full"] {
            attest(l, id);
        }
        sample(l, "codex:b-old", "5h", 0.97, Duration::hours(-1));
        sample(l, "codex:c-full", "5h", 0.64, Duration::hours(1));
        sample(l, "codex:d-bare", "5h", 0.0, Duration::hours(4));
    });
    let mut app = system(&demo);
    open(&mut app, "Plans");
    for size in SIZES {
        let out = draw(&mut app, size);
        for (id, words) in [
            ("codex:a-new", "not read yet"),
            ("codex:b-old", "not read since its reset"),
            ("codex:c-full", "rests until"),
            // A named plan does not inherit what was confirmed for its vendor.
            ("codex:d-bare", "waits for your check"),
        ] {
            if let Some(row) = out.lines().find(|l| l.contains(id)) {
                assert!(row.contains(words), "{size:?}\n{out}");
            } else {
                assert!(size.1 < 20, "{id} missing at {size:?}\n{out}");
            }
        }
    }
    open(&mut app, "codex:b-old");
    let out = draw(&mut app, WIDE);
    assert!(!out.contains("97 %"), "an old reading is gone\n{out}");
    press(&mut app, KeyCode::Esc);
    open(&mut app, "codex:d-bare");
    for size in SIZES {
        let out = draw(&mut app, size);
        assert!(out.contains("hx attest"), "{size:?}\n{out}");
        assert!(out.contains("Your limit"), "{size:?}\n{out}");
    }
}

#[test]
fn pieces_are_told_apart_and_never_added_up() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    open(&mut app, "Measuring");
    let out = draw(&mut app, WIDE);
    assert!(line(&out, "Current version").contains("never measured whole"));
    open(&mut app, "Current version");
    assert_eq!(app.overlays.len(), 1, "the pieces are on its page");
    let page = draw(&mut app, WIDE);
    assert!(page.contains("tile pack"), "{page}");
    for sum in ["1.10", "1.41", "1.55"] {
        let shown = out.contains(sum) || page.contains(sum);
        assert!(!shown, "{sum} is a sum nobody measured");
    }
    app.overlays.clear();
    app.open("p4");
    let carried = draw(&mut app, WIDE);
    assert!(carried.contains("cannot be measured here"), "{carried}");
    app.overlays.clear();

    write(&demo.home, |l| {
        l.append(
            "freeze.changed",
            "bench",
            json!({"evaluator_id": "eval-1", "frozen": true, "reason": "null copies read high"}),
        )
        .expect("freeze");
    });
    app.refresh();
    for size in SIZES {
        let out = draw(&mut app, size);
        assert!(out.contains("Measuring drifts"), "{size:?}\n{out}");
        assert!(out.contains("ull copies read high"), "{size:?}\n{out}");
    }
    press(&mut app, KeyCode::Esc);
    let out = draw(&mut app, WIDE);
    assert!(line(&out, "Measuring  ").contains("drifting, nothing is accepted"));
}

#[test]
fn the_strategist_is_switched_and_told_whether_to_ask() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    open(&mut app, "Strategist");
    open(&mut app, "Let it file questions itself");
    assert!(app.is_armed(|a| matches!(a, Act::StrategistMode { .. })));
    app.tick(0.7);
    enter(&mut app);
    let out = draw(&mut app, WIDE);
    assert!(out.contains("on and files questions itself"), "{out}");
    open(&mut app, "Turn it off");
    app.tick(0.7);
    enter(&mut app);
    assert!(!app.snap.strategist.enabled);
    open(&mut app, "Fresh start");
    assert!(app.is_armed(|a| matches!(a, Act::StrategistRestart { .. })));
    app.disarm();

    // A running harness holds the ledger that a fresh start needs.
    let _lock = running(&demo);
    app.refresh();
    open(&mut app, "Fresh start");
    assert_eq!(armed(&app), None);
}

#[test]
fn checks_put_what_needs_a_look_first() {
    let demo = DemoWorkspace::create().expect("demo");
    write(&demo.home, |l| {
        // One vendor failing is not a pass, whatever the two others say.
        l.append(
            "doctor.recorded",
            "supervisor",
            json!({"item": "D-03", "tool": "codex", "answer": "no", "checked_by": "program"}),
        )
        .expect("doctor");
    });
    let mut app = system(&demo);
    assert!(line(&draw(&mut app, WIDE), "Checks").contains("20 of 25 confirmed"));
    open(&mut app, "Checks");
    let out = draw(&mut app, WIDE);
    let row = |words: &str| out.lines().position(|l| l.contains(words)).expect("row");
    let failed = row("Sign-in works for the worker user");
    assert!(failed < row("The terms of each platform were read"));
    assert!(line(&out, "Sign-in works for the worker user").contains("failed"));
    assert!(!out.contains("No API key reaches a leg"), "it is confirmed");

    open(&mut app, "Sign-in works for the worker user");
    for size in SIZES {
        let out = draw(&mut app, size);
        assert!(out.contains("failed for codex"), "{size:?}\n{out}");
        assert!(out.contains("hx doctor --item D-03"), "{size:?}\n{out}");
    }
    assert_eq!(ui::focused_id(&app).as_deref(), Some("D-03"));
    press(&mut app, KeyCode::Esc);
    open(&mut app, "Confirmed");
    assert!(draw(&mut app, WIDE).contains("No API key reaches a leg"));
}

#[test]
fn the_choice_follows_its_plan_through_a_reload() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = system(&demo);
    open(&mut app, "Plans");
    choose(&mut app, "claude:2");
    let add = |id: &str| {
        write(&demo.home, |l| {
            let s = ProviderSlot::new(id, "agy").expect("slot");
            upsert_provider_slot(l, &s, "owner").expect("slot");
        });
    };
    add("agy:another");
    app.refresh();
    draw(&mut app, WIDE);
    assert_eq!(ui::focused_id(&app).as_deref(), Some("claude:2"));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Right);
    add("agy:third");
    app.refresh();
    enter(&mut app);
    assert_eq!(share(&app, "claude:2"), 65.0);
    assert_eq!(share(&app, "claude:1"), 85.0);
}
