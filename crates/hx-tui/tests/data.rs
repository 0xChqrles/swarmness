//! What the screen reads: nothing under seal, no number the ledger does not hold.

use std::collections::BTreeSet;
use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hx_core::{sha256_hex, Ledger};
use hx_tui::actions::Act;
use hx_tui::app::{App, View};
use hx_tui::data::{Approval, Ask};
use hx_tui::demo::DemoWorkspace;
use hx_tui::landscape::Known;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::{json, Value};

/// The demo with more events in it.
fn with(events: Vec<(&str, &str, Value)>) -> (DemoWorkspace, App) {
    let ws = DemoWorkspace::create().unwrap();
    let mut ledger = Ledger::open(&ws.home).unwrap();
    for (kind, by, data) in events {
        ledger
            .append(kind, by, data)
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    }
    drop(ledger);
    let app = App::inline(ws.home.clone(), true);
    (ws, app)
}

fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(160, 60)).unwrap();
    term.draw(|f| hx_tui::ui::render(f, app)).unwrap();
    let buf = term.backend().buffer().clone();
    let row = |y| (0..160).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n";
    (0..60).map(row).collect()
}

fn question(id: &str, kind: &str, pool: &str, base: &str) -> (&'static str, &'static str, Value) {
    let statement = if kind == "break" {
        format!("SECRET {id}")
    } else {
        format!("Try {id}")
    };
    let data = json!({"id": id, "kind": kind, "statement": statement, "class": "private",
        "origin": "owner", "goal": "g1", "base": base, "card_allowance": 3, "pool": pool});
    ("question.created", "owner", data)
}

fn ended_leg(id: &str, question: &str) -> [(&'static str, &'static str, Value); 2] {
    let start = json!({"id": id, "question": question, "purpose": "work", "family": "claude",
        "provider": "claude", "model": "m", "tool_version": "1", "base": "b1",
        "commit": "a1b2c3d4e5f60001"});
    let end = json!({"id": id, "state": "closed", "end_class": "DONE"});
    [
        ("leg.started", "runner", start),
        ("leg.ended", "runner", end),
    ]
}

fn series(n: u32, question: &str, leg: Option<&str>) -> Vec<(&'static str, &'static str, Value)> {
    let build = sha256_hex(format!("build {n}").as_bytes());
    let mut open = json!({"id": format!("s{n}"), "use": "candidate", "question": question,
        "base": "b1", "base_artifact": sha256_hex(b"demo-base-artifact-v1"), "artifact": build,
        "evaluator_id": "eval-1", "protocol_version": 1,
        "judge_lock": sha256_hex(b"demo-judge-lock-v1")});
    if let Some(leg) = leg {
        open["leg"] = json!(leg);
    }
    vec![
        (
            "artifact.built",
            "bench",
            json!({"hash": build, "commit": format!("a1b2c3d4e5f7{n:04}"), "use": "candidate",
                "exact": true, "toolchain": "r", "flags": ""}),
        ),
        ("series.opened", "bench", open),
    ]
}

fn verdict(n: u32, outcome: &str, mean: f64) -> (&'static str, &'static str, Value) {
    let data = json!({"id": format!("v{n}"), "series": format!("s{n}"), "outcome": outcome,
        "mean": mean, "se": 0.05, "jobs_used": 4, "jobs": ["j1"], "plan": {},
        "protocol_version": 1, "judge_lock": sha256_hex(b"demo-judge-lock-v1"),
        "origin": "measured", "rung": "local"});
    ("verdict.recorded", "bench", data)
}

fn price(id: &str, leg: Option<&str>, pool: &str, v: f64) -> (&'static str, &'static str, Value) {
    let mut data = json!({"id": id, "kind": "price", "statement": format!("SECRET size {id}"),
        "origin": "measured", "base": "b1", "class": "private", "removed": pool, "pool": pool,
        "value": v, "se": 0.05, "jobs": 4});
    if let Some(leg) = leg {
        data["leg"] = json!(leg);
    }
    ("claim.added", "bench", data)
}

fn known(app: &App, pool: &str) -> Known {
    let land = &app.snap.landscape;
    let i = land.pools.iter().position(|p| p.key == pool).unwrap();
    land.known(land.records.len()).swap_remove(i)
}

/// A leg that ended with one build ruled and another still being judged, what it wrote about its
/// pool, and a `break` leg with a price and a reason of its own.
fn sealed() -> Vec<(&'static str, &'static str, Value)> {
    let mut all = vec![question("q60", "build", "second_pass", "b1")];
    all.extend(ended_leg("l60", "q60"));
    all.extend(series(59, "q60", Some("l60")));
    all.extend(series(60, "q60", Some("l60")));
    all.push(verdict(59, "level", 0.77));
    all.push((
        "claim.added",
        "runner",
        json!({"id": "c60", "kind": "closure", "leg": "l60", "origin": "derived", "base": "b1",
            "class": "private", "pool": "second_pass", "statement": "SECRET statement",
            "form": "SECRET form", "killed_by": "SECRET killer", "reason": "SECRET killer",
            "scope": "form", "verdict": "v59", "evidence": ["v59"]}),
    ));
    all.push(question("q70", "break", "break_pool", "b1"));
    all.extend(ended_leg("l70", "q70"));
    all.push(price("c70", Some("l70"), "break_pool", 3.33));
    let blocked = json!({"id": "q70", "state": "blocked", "reason": "SECRET reason"});
    all.push(("question.changed", "supervisor", blocked));
    all
}

#[test]
fn what_is_sealed_reaches_no_screen_no_search_and_no_page() {
    let (_ws, mut app) = with(sealed());
    assert!(app.snap.leg("l60").unwrap().sealed && app.snap.leg("l70").is_none());
    let check = |app: &mut App, at: &str| {
        let shown = screen(app);
        for word in ["SECRET", "0.77", "3.33", "break_pool", "q70"] {
            assert!(!shown.contains(word), "{word} in {at}\n{shown}");
        }
    };
    for view in View::ALL {
        app.go(view);
        for code in [KeyCode::Right, KeyCode::Down] {
            for _ in 0..30 {
                check(&mut app, view.label());
                app.tick(0.2);
                app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
            }
        }
        app.overlays.clear();
    }
    for query in ["second", "secret", "break", "c60", "c70"] {
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        app.paste(query);
        let shown = screen(&mut app);
        assert!(!shown.contains("SECRET") && !shown.contains("3.33"));
        app.overlays.clear();
    }
    for id in ["c60", "l60", "q60", "v59", "s59", "c70", "l70", "s70"] {
        app.open(id);
        check(&mut app, id);
        app.overlays.clear();
    }
    // The owner still learns that a check is held up, and nothing about it.
    let alert = |a: &Ask| matches!(a, Ask::Alert(a) if a.kind == "question_blocked");
    assert!(app.snap.asks.iter().any(alert));
}

#[test]
fn what_is_left_in_a_pool_is_only_said_when_it_is_known() {
    let mut events = vec![question("q91", "build", "again", "b1")];
    events.extend(series(91, "q91", None));
    events.push(verdict(91, "accepted", 0.68));
    events.push(price("c91", None, "again", 0.40));
    let (_ws, app) = with(events);
    let pool = known(&app, "again");
    assert_eq!(pool.left(), Some(0.40), "measured after the gain");

    let mut events = vec![price("c92", None, "twice", 1.0)];
    for (n, mean) in [(92, 0.5), (93, 0.4)] {
        let q = format!("q{n}");
        events.push(question(&q, "build", "twice", "b1"));
        events.extend(series(n, &q, None));
        events.push(verdict(n, "accepted", mean));
    }
    let (_ws, app) = with(events);
    assert_eq!(
        known(&app, "twice").left(),
        None,
        "two gains measured apart"
    );
}

#[test]
fn a_plan_that_was_never_read_is_unknown_and_not_a_copy_of_another() {
    let ws = DemoWorkspace::create().unwrap();
    let mut ledger = Ledger::open(&ws.home).unwrap();
    let slot = hx_core::ProviderSlot::new("claude:new", "claude").unwrap();
    hx_core::upsert_provider_slot(&mut ledger, &slot, "owner").unwrap();
    drop(ledger);
    let app = App::inline(ws.home.clone(), true);
    let slots = &app.snap.slots;
    let new = slots.iter().find(|s| s.slot.slot_id == "claude:new");
    assert!(new.unwrap().windows.is_empty());
}

#[test]
fn a_planted_action_cannot_be_told_from_a_real_one_even_after_approval() {
    let action = |id: &str, canary: bool| {
        let data = json!({"id": id, "goal": "g1", "type": "publish_note", "mode": "manual",
            "payload": sha256_hex(id.as_bytes()), "state": "staged", "canary": canary});
        ("action.changed", "release", data)
    };
    let (_ws, mut app) = with(vec![action("a7", true), action("a8", false)]);
    let mut waiting = vec![app.snap.waiting()];
    for id in ["a7", "a8"] {
        let staged = app.snap.asks.iter().find_map(|a| match a {
            Ask::Approval(a) if a.id() == id => Some(a.clone()),
            _ => None,
        });
        app.perform(Act::Approve(staged.unwrap()));
        waiting.push(app.snap.waiting());
    }
    assert_eq!(waiting[0] - waiting[1], waiting[1] - waiting[2]);
    let approved: BTreeSet<&str> = app.snap.approved.iter().map(Approval::id).collect();
    assert!(approved.contains("a7") && approved.contains("a8"));
}

#[test]
fn a_page_says_what_happened_and_not_its_opposite() {
    // Declined by the owner: nothing was ever sent.
    let (_ws, mut app) = with(Vec::new());
    let release = app.snap.asks.iter().find_map(|a| match a {
        Ask::Approval(a) if a.id() == "r1" => Some(a.clone()),
        _ => None,
    });
    app.perform(Act::Decline(release.unwrap()));
    app.open("r1");
    let page = screen(&mut app);
    assert!(page.contains("never sent") && !page.contains("sent and refused"));

    // A tree that lost against its parent, and a gain that surprised nobody.
    let mut question = question("q77", "build", "tail_merge", "b1");
    question.2["unsteered"] = json!(true);
    let mut events = vec![question];
    events.extend(ended_leg("l77", "q77"));
    events.extend(series(77, "q77", Some("l77")));
    events.push(verdict(77, "worse", -0.77));
    events.push((
        "base.changed",
        "bench",
        json!({"id": "b2", "commit": "a1b2c3d4e5f70077", "artifact": sha256_hex(b"build 77"),
            "origin": "ours", "lineage": "main", "parent": "b1", "pieces": ["p1"],
            "class": "private", "verdict": "v77"}),
    ));
    let (_ws, mut app) = with(events);
    app.go(View::System);
    app.tick(1.0);
    app.open("b2");
    assert!(!screen(&mut app).contains("real gain"));
    app.overlays.clear();
    app.go(View::System);
    app.tick(1.0);
    app.open("v77");
    let page = screen(&mut app);
    assert!(!page.contains("surprise"), "{page}");
}

#[test]
fn a_view_that_was_lost_is_read_from_the_log() {
    let ws = DemoWorkspace::create().unwrap();
    let whole = App::inline(ws.home.clone(), true);
    std::fs::remove_file(Path::new(&ws.home).join("ledger/view.sqlite")).unwrap();
    let app = App::inline(ws.home.clone(), true);
    assert!(app.stale.is_none(), "{:?}", app.stale);
    assert_eq!(app.snap.legs, whole.snap.legs);
    assert_eq!(app.snap.landscape, whole.snap.landscape);
    assert!(
        !ws.home.join("ledger/view.sqlite").exists(),
        "looking never writes"
    );
}

#[test]
fn a_version_made_of_a_sealed_result_shows_no_number() {
    let mut events = sealed();
    events.push((
        "base.changed",
        "bench",
        json!({"id": "b2", "commit": "a1b2c3d4e5f70059", "artifact": sha256_hex(b"build 59"),
            "origin": "ours", "lineage": "main", "parent": "b1", "pieces": ["p1"],
            "class": "private", "verdict": "v59"}),
    ));
    let (_ws, mut app) = with(events);
    app.go(View::System);
    app.tick(1.0);
    app.open("b2");
    let page = screen(&mut app);
    assert!(!page.contains("0.77"), "{page}");
}

#[test]
fn a_guessed_ceiling_is_called_a_guess() {
    let mut guess = price("c93", None, "hunch", 9.0);
    guess.2["origin"] = json!("guessed");
    guess.2.as_object_mut().unwrap().remove("jobs");
    let (_ws, mut app) = with(vec![question("q93", "build", "hunch", "b1"), guess]);
    assert!(!known(&app, "hunch").price_measured);
    app.range.pool = Some("hunch".to_string());
    app.tick(2.0);
    let said = screen(&mut app);
    assert!(said.contains("at most +9.00 there, by a guess"), "{said}");
}

#[test]
fn a_check_that_always_says_the_same_has_no_error_to_compare_with() {
    let mut events = vec![question("q94", "build", "exact", "b1")];
    events.extend(series(94, "q94", None));
    let mut ruled = verdict(94, "accepted", 3.0);
    ruled.2["se"] = json!(0.0);
    events.push(ruled);
    let (_ws, mut app) = with(events);
    app.go(View::System);
    app.tick(1.0);
    app.open("v94");
    let page = screen(&mut app);
    assert!(page.contains("It came out the same every time."), "{page}");
    assert!(!page.contains("times its own error"), "{page}");
}
