//! What the owner decides, and what no key may decide for them.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use hx_core::{
    list_proposals, list_routing_rules, sha256_hex, stage_or_file_proposal, Ledger,
    ProposalRequest, RouteFallback,
};
use hx_tui::actions::{Act, Pick};
use hx_tui::app::{App, Intent, Purpose, View};
use hx_tui::data::{Approval, Ask};
use hx_tui::demo::DemoWorkspace;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::{json, Value};
use tempfile::TempDir;

const SIZES: [(u16, u16); 5] = [(160, 48), (120, 36), (80, 24), (60, 20), (40, 12)];

fn frame(app: &mut App, (w, h): (u16, u16)) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    term.draw(|f| hx_tui::ui::render(f, app)).expect("draw");
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn wait(app: &mut App, secs: f64) {
    for _ in 0..(secs / 0.2).ceil() as usize {
        app.tick(0.2);
    }
}

/// Enter for what is armed, then the moment in which nothing is taken as an answer.
fn confirm(app: &mut App) {
    wait(app, 0.7);
    press(app, KeyCode::Enter);
}

fn demo() -> (DemoWorkspace, App) {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = App::inline(demo.home.clone(), true);
    app.go(View::Decide);
    frame(&mut app, SIZES[0]);
    (demo, app)
}

/// Brings one item to the front, drawn wide.
fn show(app: &mut App, key: &str) -> String {
    app.decide_on(key);
    wait(app, 0.6);
    frame(app, SIZES[0])
}

fn proposals(app: &App) -> Vec<String> {
    app.snap
        .asks
        .iter()
        .filter_map(|a| match a {
            Ask::Proposal(p) => Some(p.id.clone()),
            _ => None,
        })
        .collect()
}

fn events(home: &std::path::Path) -> usize {
    let log = std::fs::read_to_string(home.join("ledger/events.jsonl")).expect("events");
    log.lines().count()
}

fn ratings(home: &std::path::Path) -> Vec<Value> {
    let ledger = Ledger::open_read_only(home).expect("ledger");
    let events = ledger.all_events().expect("events");
    events
        .into_iter()
        .filter(|e| e.event_type == "rating.recorded")
        .map(|e| {
            assert_eq!(e.by, "owner");
            e.data
        })
        .collect()
}

/// What another program writes while the screen is open.
fn append(home: &std::path::Path, kind: &str, by: &str, data: Value) {
    let mut ledger = Ledger::open(home).expect("ledger");
    ledger.append(kind, by, data).expect("event");
}

fn demo_goal(home: &std::path::Path) -> String {
    let ledger = Ledger::open_read_only(home).expect("ledger");
    let goal = "SELECT id FROM goal LIMIT 1";
    let conn = ledger.connection();
    conn.query_row(goal, [], |r| r.get(0)).expect("goal")
}

fn flat(text: &str) -> String {
    let text = text.replace(['│', '┃'], " ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn squeeze(text: &str) -> String {
    text.chars().filter(char::is_ascii_alphanumeric).collect()
}

#[test]
fn every_item_draws_at_every_size_and_so_does_an_empty_desk() {
    let (_demo, mut app) = demo();
    for size in SIZES {
        app.decide = Default::default();
        frame(&mut app, size);
        for _ in 0..app.snap.asks.len() {
            press(&mut app, KeyCode::Enter);
            let text = frame(&mut app, size);
            assert!(text.contains("Decide"), "{size:?}");
            press(&mut app, KeyCode::PageDown);
            press(&mut app, KeyCode::Right);
            frame(&mut app, size);
            app.overlays.clear();
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Down);
            wait(&mut app, 0.4);
        }
    }

    let dir = TempDir::new().expect("dir");
    append(
        dir.path(),
        "heartbeat.sent",
        "supervisor",
        json!({ "state": "running" }),
    );
    let mut app = App::inline(dir.path().to_path_buf(), false);
    app.go(View::Decide);
    for size in SIZES {
        let text = flat(&frame(&mut app, size));
        assert!(
            text.contains("Nothing needs you. The harness is not running."),
            "{size:?}\n{text}"
        );
        for key in ['a', 'x', 'c'] {
            press(&mut app, KeyCode::Char(key));
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.armed.is_none() && app.composer.is_none());
    }
}

#[test]
fn proposals_are_accepted_and_rejected_in_the_real_ledger() {
    let (demo, mut app) = demo();
    let waiting = proposals(&app);
    assert_eq!(waiting.len(), 3);

    let text = show(&mut app, &waiting[0]);
    assert!(flat(&text).contains("up to 3 measurements") && text.contains("It rests on"));
    let before = events(&demo.home);
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert!(
        app.armed.is_none(),
        "control and a letter is not the letter"
    );
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(events(&demo.home), before, "one key never writes");
    assert!(app.is_armed(|a| matches!(a, Act::AcceptProposal { id } if *id == waiting[0])));
    confirm(&mut app);
    assert_eq!(proposals(&app), waiting[1..]);
    assert!(app
        .note
        .as_ref()
        .is_some_and(|n| n.text.contains("Accepted")));

    // Its neighbour is in front now, with nothing armed.
    frame(&mut app, SIZES[0]);
    wait(&mut app, 0.6);
    assert_eq!(hx_tui::ui::focused_id(&app), Some(waiting[1].clone()));
    press(&mut app, KeyCode::Char('x'));
    assert!(app.is_composing(|p| matches!(p, Purpose::Reject { .. })));
    typed(&mut app, "defer until after combine");
    assert!(frame(&mut app, SIZES[0]).contains("defer until after combine"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(proposals(&app), waiting[2..]);
    assert!(app
        .note
        .as_ref()
        .is_some_and(|n| n.text.contains("declined")));

    let ledger = Ledger::open_read_only(&demo.home).expect("ledger");
    let accepted = list_proposals(&ledger, None, Some("accepted")).expect("accepted");
    assert!(accepted.iter().any(|p| p.id == waiting[0]));
    let rejected = list_proposals(&ledger, None, Some("rejected")).expect("rejected");
    let rejected = rejected
        .iter()
        .find(|p| p.id == waiting[1])
        .expect("recorded");
    assert_eq!(
        rejected.reason.as_deref(),
        Some("defer until after combine")
    );
}

#[test]
fn a_name_is_the_same_in_the_list_and_on_the_sheet_and_carries_no_id_of_ours() {
    let (_demo, mut app) = demo();
    for ask in app.snap.asks.clone() {
        let name = hx_tui::ui::decide::title(&app.snap, &ask);
        assert!(!name.contains("g1") && !name.contains("q4"), "{name}");
        let start: String = name.chars().take(30).collect();
        let text = show(&mut app, &ask.key());
        assert_eq!(text.matches(&start).count(), 2, "{name}\n{text}");
    }
}

#[test]
fn an_item_answered_elsewhere_takes_what_was_armed_or_written_with_it() {
    for key in ['a', 'x'] {
        let (demo, mut app) = demo();
        let proposal = proposals(&app)[0].clone();
        show(&mut app, &proposal);
        press(&mut app, KeyCode::Char(key));
        if key == 'x' {
            typed(&mut app, "too broad");
        }
        let mut ledger = Ledger::open(&demo.home).expect("ledger");
        hx_core::reject_proposal(&mut ledger, &proposal, None, "owner").expect("reject");
        drop(ledger);
        app.refresh();
        frame(&mut app, SIZES[0]);
        assert!(app.armed.is_none() && app.composer.is_none());
        let left = proposals(&app);
        confirm(&mut app);
        assert_eq!(proposals(&app), left);
        let kept = app.draft(&Purpose::Reject { proposal });
        assert_eq!(kept.is_some(), key == 'x', "what was typed is kept");
    }
}

#[test]
fn a_key_held_down_decides_one_thing_only() {
    let (_demo, mut app) = demo();
    let first = proposals(&app)[0].clone();
    show(&mut app, &first);
    press(&mut app, KeyCode::Char('a'));
    confirm(&mut app);
    let left = proposals(&app);
    for _ in 0..20 {
        frame(&mut app, SIZES[0]);
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Enter);
        assert!(app.armed.is_none(), "the next item was armed by a held key");
        assert!(app.overlays.is_empty());
    }
    assert_eq!(proposals(&app), left);
}

#[test]
fn the_selection_stays_on_its_record_when_others_arrive() {
    let (demo, mut app) = demo();
    show(&mut app, "r1");
    let goal = demo_goal(&demo.home);
    append(
        &demo.home,
        "action.changed",
        "release",
        json!({
            "id": "a2", "goal": goal, "type": "publish_note", "mode": "manual",
            "payload": sha256_hex(b"another"), "state": "staged", "canary": false,
        }),
    );
    app.refresh();
    frame(&mut app, SIZES[0]);
    press(&mut app, KeyCode::Char('a'));
    assert!(app.is_armed(|a| matches!(a, Act::Approve(r) if r.id() == "r1")));
}

#[test]
fn an_approval_is_given_then_taken_back() {
    let (_demo, mut app) = demo();
    show(&mut app, "a1");
    press(&mut app, KeyCode::Char('a'));
    confirm(&mut app);
    let approved = |app: &App| app.snap.approved.iter().any(|a| a.id() == "a1");
    assert!(approved(&app));

    // What is answered leaves its place to the next thing that waits.
    frame(&mut app, SIZES[0]);
    assert_eq!(hx_tui::ui::focused_id(&app).as_deref(), Some("r1"));
    let text = show(&mut app, "a1");
    assert!(
        text.contains("Take it back") && text.contains("23 h 59 more"),
        "{text}"
    );
    // The harness refuses "done" before the release program has handed it over.
    assert!(!text.contains("hx act done"), "{text}");
    // It is one item, although the ledger also lists it as work for the owner's hands.
    assert_eq!(text.matches("Publish note").count(), 2, "{text}");

    press(&mut app, KeyCode::Char('a'));
    assert!(app.armed.is_none(), "it cannot be approved twice");
    press(&mut app, KeyCode::Char('x'));
    confirm(&mut app);
    assert!(!approved(&app));
    let is_a1 = |a: &Ask| matches!(a, Ask::Approval(a) if a.id() == "a1" && !a.is_approved());
    assert!(app.snap.asks.iter().any(is_a1), "it waits again");
}

#[test]
fn an_approval_shows_the_whole_hash_and_says_what_it_cannot_show() {
    let (demo, mut app) = demo();
    let digest = |app: &App, id: &str| -> String {
        app.snap
            .asks
            .iter()
            .find_map(|a| match a {
                Ask::Approval(a) if a.id() == id => Some(a.digest().to_string()),
                _ => None,
            })
            .expect("approval")
    };
    let hash = digest(&app, "a1");
    let text = show(&mut app, "a1");
    assert!(squeeze(&text).contains(&hash), "{text}");
    assert!(text.contains("not its content"));
    press(&mut app, KeyCode::Char('c'));
    assert_eq!(app.copy.as_ref(), Some(&hash));

    // The same item as a planted check must look exactly the same.
    let staged = |app: &mut App, canary: bool| {
        let goal = demo_goal(&demo.home);
        let data = json!({
            "id": "a1", "goal": goal, "type": "publish_note", "mode": "manual",
            "payload": hash, "state": "staged", "canary": canary,
        });
        append(&demo.home, "action.changed", "release", data);
        app.refresh();
        app.decide = Default::default();
        show(app, "a1")
    };
    let (real, planted) = (staged(&mut app, false), staged(&mut app, true));
    assert!(!planted.to_lowercase().contains("canary"));
    // The letters only: the drawings move with the time.
    let words = |t: &str| {
        t.chars()
            .filter(|c| c.is_ascii_graphic())
            .collect::<String>()
    };
    assert_eq!(words(&real), words(&planted));
}

#[test]
fn a_release_is_approved_with_an_export_report_and_never_without_one() {
    let (demo, mut app) = demo();
    Ledger::open_read_only(&demo.home)
        .expect("ledger")
        .verify()
        .expect("the demo ledger verifies");
    let text = show(&mut app, "r1");
    assert!(
        text.contains("It sends 4 files. 3 others held back.") && text.contains("src/reduce.rs"),
        "{text}"
    );
    assert!(text.contains("78 %") && !text.contains("verified"));
    press(&mut app, KeyCode::Char('a'));
    confirm(&mut app);
    assert!(app.snap.approved.iter().any(|a| a.id() == "r1"));

    let tree = sha256_hex(b"tree-r2-missing-report");
    append(
        &demo.home,
        "release.changed",
        "release",
        json!({ "id": "r2", "tree": tree, "state": "staged" }),
    );
    app.refresh();
    let text = show(&mut app, "r2");
    assert!(text.contains("It has no export report"), "{text}");
    assert!(text.contains("No list of its files can be read"), "{text}");
    assert!(text.contains("was never computed") && !text.contains("a  Approve"));
    press(&mut app, KeyCode::Char('a'));
    assert!(app.armed.is_none());
    press(&mut app, KeyCode::Char('x'));
    assert!(app.is_armed(|a| matches!(a, Act::Decline(Approval::Release(r)) if r.id == "r2")));
}

#[test]
fn blind_pairs_show_two_texts_and_nothing_else_and_only_enter_records() {
    let (demo, mut app) = demo();
    assert_eq!(app.snap.pairs.len(), 3);
    show(&mut app, "ratings");
    press(&mut app, KeyCode::Enter);
    for size in SIZES {
        let text = frame(&mut app, size);
        for hidden in [
            "lineage", "secret_", "claude", "gpt", "gemini", "n1-p0", "it-1", "fresh", "fit",
        ] {
            assert!(!text.contains(hidden), "{hidden} shows at {size:?}\n{text}");
        }
    }
    assert_eq!(
        hx_tui::ui::focused_id(&app),
        None,
        "the pair has no name to copy"
    );

    let before = events(&demo.home);
    let first = app.snap.pairs[0].clone();
    for code in [
        KeyCode::Enter,
        KeyCode::Left,
        KeyCode::Down,
        KeyCode::Up,
        KeyCode::Right,
    ] {
        press(&mut app, code);
        wait(&mut app, 0.4);
        assert!(app.armed.is_none(), "{code:?} only leans");
    }
    wait(&mut app, 40.0);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    assert!(app.is_armed(|a| matches!(
        a,
        Act::Rate {
            pick: Pick::Left,
            ..
        }
    )));
    // Leaning again lets go of it.
    press(&mut app, KeyCode::Left);
    assert!(app.armed.is_none());
    assert_eq!(events(&demo.home), before);
    press(&mut app, KeyCode::Enter);
    confirm(&mut app);

    let rated = ratings(&demo.home);
    assert_eq!(rated.len(), 1);
    assert_eq!(rated[0]["pair"], json!(first.pair));
    let seconds = rated[0]["seconds"].as_u64().expect("seconds");
    assert!(
        (40..60).contains(&seconds),
        "{seconds} s is not the time it took"
    );
    assert_eq!(app.snap.pairs.len(), 2);
    assert!(app.snap.rating_minutes.0 > 0.0);

    // The next pair starts from nothing: held keys do not rate it.
    for _ in 0..10 {
        frame(&mut app, SIZES[1]);
        press(&mut app, KeyCode::Enter);
    }
    wait(&mut app, 1.0);
    press(&mut app, KeyCode::Enter);
    assert!(app.armed.is_none());
    assert_eq!(app.snap.pairs.len(), 2);

    // A screen left open does not eat the week.
    wait(&mut app, 2000.0);
    press(&mut app, KeyCode::Char('='));
    press(&mut app, KeyCode::Enter);
    assert!(app.is_armed(|a| matches!(
        a,
        Act::Rate {
            pick: Pick::Tie,
            seconds: 300,
            ..
        }
    )));
}

/// A ledger with one set of pairs, given as `(id, left text, right text, use)`.
fn anchors(minutes: f64, texts: &[&str], pairs: Value) -> TempDir {
    let dir = TempDir::new().expect("dir");
    let mut ledger = Ledger::open(dir.path()).expect("ledger");
    let charter = format!(
        "[goal]\nstatement = \"Test real anchor set rating\"\nhorizon = \"2099-01-01T00:00:00Z\"\n\
         class = \"private\"\n\n[done]\ntext = \"Complete test\"\n\n[budget]\n\
         owner_minutes_per_week = {minutes:?}\n"
    );
    hx_core::record_charter(&mut ledger, "g1", &charter, "owner").expect("charter");
    let items: Vec<Value> = texts
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let blob = ledger.store_blob(text.as_bytes()).expect("blob");
            json!({
                "id": format!("a{}", i + 1), "blob": blob,
                "source": "secret-src", "lineage": "hidden-lin",
            })
        })
        .collect();
    // No blob is stored under the set's own hash, as with a real set.
    ledger
        .append(
            "anchors.recorded",
            "bench",
            json!({
                "id": "n99", "goal": "g1", "hash": sha256_hex(b"canonical-hash-not-a-blob-file"),
                "items": items, "pairs": pairs, "lineages": ["hidden-lin"],
            }),
        )
        .expect("anchors");
    dir
}

#[test]
fn a_real_anchor_set_keeps_its_sides_and_the_weekly_minutes() {
    let dir = anchors(
        1.5,
        &["Candidate alpha", "Candidate beta", "Candidate gamma"],
        json!([
            {"id": "p01", "a": "a1", "b": "a2", "use": "test"},
            {"id": "p02", "a": "a2", "b": "a3", "use": "fit"}
        ]),
    );
    let mut app = App::inline(dir.path().to_path_buf(), false);
    app.go(View::Decide);
    assert_eq!(app.snap.pairs.len(), 2);
    let (p01, p02) = (app.snap.pairs[0].clone(), app.snap.pairs[1].clone());
    app.decide_on("ratings");
    frame(&mut app, SIZES[0]);
    press(&mut app, KeyCode::Enter);
    let text = frame(&mut app, SIZES[0]);
    assert!(text.contains(&p01.left) && text.contains(&p01.right));
    assert!(!text.contains("secret") && !text.contains("hidden"));

    wait(&mut app, 95.0);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    confirm(&mut app);
    assert_eq!(app.snap.pairs, [p02], "the other pair keeps its sides");
    let rated = ratings(dir.path());
    // `a` is alpha, wherever it stood.
    let left_is_alpha = p01.left.contains("alpha");
    assert_eq!(
        rated[0]["choice"],
        json!(if left_is_alpha { "a" } else { "b" })
    );

    // The week's minutes are given: the next one is not taken.
    frame(&mut app, SIZES[0]);
    wait(&mut app, 1.0);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    confirm(&mut app);
    assert!(app.armed.is_none());
    assert_eq!(ratings(dir.path()).len(), 1);
    assert!(frame(&mut app, SIZES[0]).contains("This week's minutes are given"));
}

#[test]
fn long_candidates_scroll_together_to_their_last_line() {
    let long: String = (0..80)
        .map(|i| format!("Sentence {i} of a text that goes on for quite a while.\n"))
        .chain(["日本語の最後".to_string(), " END".to_string()])
        .collect();
    let dir = anchors(
        30.0,
        &[&long, "short one"],
        json!([{"id": "p01", "a": "a1", "b": "a2", "use": "test"}]),
    );
    for size in SIZES {
        let mut app = App::inline(dir.path().to_path_buf(), false);
        app.go(View::Decide);
        app.decide_on("ratings");
        frame(&mut app, size);
        press(&mut app, KeyCode::Enter);
        let text = frame(&mut app, size);
        assert!(text.contains("Sentence 0") && !text.contains("END"));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(app.armed.is_none(), "down reads on before it means a tie");
        press(&mut app, KeyCode::End);
        let text = frame(&mut app, size);
        assert!(
            text.contains("END") && text.contains("short one"),
            "{size:?}\n{text}"
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(app.is_armed(|a| matches!(
            a,
            Act::Rate {
                pick: Pick::Tie,
                ..
            }
        )));
    }
}

#[test]
fn a_route_proposal_says_where_and_becomes_a_rule() {
    let (demo, mut app) = demo();
    let rules = app.snap.rules.len();
    let mut ledger = Ledger::open(&demo.home).expect("ledger");
    let goal = demo_goal(&demo.home);
    let slot = Some("codex:main".to_string());
    let req = ProposalRequest::route(&goal, "build", slot, None, None, RouteFallback::Auto, None)
        .with_route_note("Builds finish sooner there".to_string());
    stage_or_file_proposal(&mut ledger, &req).expect("proposal");
    drop(ledger);
    app.refresh();
    let id = proposals(&app).pop().expect("route proposal");
    let text = show(&mut app, &id);
    assert!(
        text.contains("Send “build” questions to codex:main"),
        "{text}"
    );
    assert!(text.contains("Builds finish sooner there"));
    press(&mut app, KeyCode::Char('a'));
    confirm(&mut app);
    assert_eq!(app.snap.rules.len(), rules + 1);
    let ledger = Ledger::open_read_only(&demo.home).expect("ledger");
    let stored = list_routing_rules(&ledger).expect("rules");
    assert!(stored
        .iter()
        .any(|r| r.question_kind == "build" && r.preferred_slot.as_deref() == Some("codex:main")));
}

#[test]
fn everything_a_proposal_carries_is_on_its_sheet_and_nothing_sealed() {
    let (demo, mut app) = demo();
    let sealed = app.snap.legs.iter().find(|l| l.sealed).expect("sealed leg");
    let sealed = sealed.id.clone();
    let goal = demo_goal(&demo.home);
    let statement = "word ".repeat(90) + "LAST";
    append(
        &demo.home,
        "proposal.changed",
        "runner",
        json!({
            "id": "pr99", "goal": goal, "action": "ask", "state": "staged",
            "payload": {
                "kind": "build", "statement": statement, "sources": ["v1", sealed],
                "hypothesis": "Lines stay warm", "rationale": "Seen twice",
                "deadline": "tomorrow", "card_allowance": 7,
            },
        }),
    );
    app.refresh();
    app.decide_on("pr99");
    for size in SIZES {
        app.decide = Default::default();
        frame(&mut app, size);
        app.decide_on("pr99");
        press(&mut app, KeyCode::Enter);
        app.overlays.clear();
        let mut seen = String::new();
        for _ in 0..60 {
            seen.push_str(&flat(&frame(&mut app, size)));
            press(&mut app, KeyCode::PageDown);
        }
        for part in [
            "LAST",
            "Lines stay warm",
            "Seen twice",
            "Deadline: tomorrow",
            "up to 7",
            "+0.42",
            "1 record not shown here",
        ] {
            assert!(seen.contains(part), "{part} is missing at {size:?}");
        }
        assert!(!seen.contains(&sealed), "{sealed} is sealed");
    }
}

#[test]
fn on_a_narrow_screen_an_answer_needs_the_sheet_in_sight() {
    let (_demo, mut app) = demo();
    let id = proposals(&app)[0].clone();
    app.decide_on(&id);
    wait(&mut app, 0.6);
    frame(&mut app, (60, 20));
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Char('x'));
    assert!(app.armed.is_none() && app.composer.is_none());
    press(&mut app, KeyCode::Enter);
    assert!(frame(&mut app, (60, 20)).contains("It rests on"));
    press(&mut app, KeyCode::Char('a'));
    assert!(app.armed.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.armed.is_none());
    press(&mut app, KeyCode::Esc);
    assert!(!frame(&mut app, (60, 20)).contains("It rests on"));
}

#[test]
fn the_answers_are_controls_for_the_mouse_too() {
    let (_demo, mut app) = demo();
    let id = proposals(&app)[0].clone();
    show(&mut app, &id);
    let accept = Intent::Arm(Box::new(Act::AcceptProposal { id: id.clone() }));
    let at = app
        .hits()
        .iter()
        .find(|(_, i)| *i == accept)
        .map(|(r, _)| *r)
        .expect("accept is drawn");
    let click = |app: &mut App| {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: at.x + 2,
            row: at.y + 1,
            modifiers: KeyModifiers::NONE,
        });
    };
    click(&mut app);
    assert!(app.armed.is_some());
    assert!(proposals(&app).contains(&id));
    wait(&mut app, 0.7);
    frame(&mut app, SIZES[0]);
    click(&mut app);
    assert!(!proposals(&app).contains(&id));
    // Evidence opens from the sheet.
    assert!(app.hits().iter().any(|(_, i)| matches!(i, Intent::Open(_))));
}

#[test]
fn an_alert_names_what_settles_it() {
    let (demo, mut app) = demo();
    // Nothing waits for the owner before somebody wrote a plan.
    let asks = |app: &App| {
        app.snap
            .asks
            .iter()
            .filter(|a| matches!(a, Ask::Alert(a) if a.kind.contains("plan_")))
            .count()
    };
    assert_eq!(asks(&app), 0);
    append(
        &demo.home,
        "plan.recorded",
        "runner",
        json!({
            "id": "pl1", "goal": demo_goal(&demo.home), "kind": "program",
            "plan": sha256_hex(b"plan"), "valid": true,
        }),
    );
    app.refresh();
    let text = show(&mut app, "alert:plan_awaits_owner:g1");
    assert!(text.contains("hx judge adopt pl1"), "{text}");
    // Coming back to it puts nothing in front of it.
    show(&mut app, "alert:plan_awaits_owner:g1");
    assert!(app.overlays.is_empty());
    press(&mut app, KeyCode::Char('c'));
    assert_eq!(app.copy.as_deref(), Some("hx judge adopt pl1"));

    append(
        &demo.home,
        "question.changed",
        "supervisor",
        json!({ "id": "q3", "state": "blocked", "reason": "failed twice" }),
    );
    app.refresh();
    let text = show(&mut app, "alert:question_blocked:q3");
    assert!(
        text.contains("Reopen") && text.contains("hx drop q3"),
        "{text}"
    );
    press(&mut app, KeyCode::Char('a'));
    assert!(app.is_composing(|p| matches!(p, Purpose::Reopen { target } if target == "q3")));
    press(&mut app, KeyCode::Esc);

    app.perform(Act::EndLease);
    let key = app
        .snap
        .asks
        .iter()
        .map(Ask::key)
        .find(|k| k.contains("lease"))
        .expect("a lease alert");
    show(&mut app, &key);
    press(&mut app, KeyCode::Char('a'));
    assert!(app.is_armed(|a| matches!(a, Act::Lease { .. })));
}

#[test]
fn with_motion_off_nothing_moves_by_itself() {
    let (_demo, mut app) = demo();
    app.motion = false;
    app.note = None;
    for key in ["a1", "pr1", "pr2", "ratings"] {
        show(&mut app, key);
        let still = frame(&mut app, SIZES[1]);
        wait(&mut app, 3.0);
        assert_eq!(still, frame(&mut app, SIZES[1]), "{key}");
    }
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Left);
    let still = frame(&mut app, SIZES[1]);
    wait(&mut app, 3.0);
    assert_eq!(still, frame(&mut app, SIZES[1]));
}

#[test]
fn what_is_handed_over_waits_for_the_owner_and_says_how_to_close_it() {
    let (demo, mut app) = demo();
    show(&mut app, "a1");
    press(&mut app, KeyCode::Char('a'));
    confirm(&mut app);
    let waiting = app.snap.waiting();
    let Some(Approval::Action(a)) = app.snap.approved.iter().find(|a| a.id() == "a1").cloned()
    else {
        panic!("a1 is approved");
    };
    append(
        &demo.home,
        "action.changed",
        "release",
        json!({
            "id": "a1", "goal": a.goal, "type": a.action_type, "mode": "manual",
            "payload": a.payload, "state": "handed", "canary": false,
        }),
    );
    app.refresh();
    assert_eq!(app.snap.waiting(), waiting + 1);
    let text = show(&mut app, "a1");
    assert!(text.contains("Yours to do: publish note"), "{text}");
    assert!(text.contains("hx act done a1 --id <outside-id>"), "{text}");
    assert!(!text.contains("Take it back"), "it is too late for that");
}

#[test]
fn a_long_statement_never_hides_what_the_program_says() {
    let (demo, mut app) = demo();
    let mut ledger = Ledger::open(&demo.home).expect("ledger");
    let words = format!(
        "Long story. {}The very end",
        "and then some more ".repeat(120)
    );
    let mut request = ProposalRequest::ask(demo_goal(&demo.home), "account", &words);
    request.sources = vec!["c1".to_string()];
    request.pool = Some("scratch_align".to_string());
    request.price = Some("c1".to_string());
    stage_or_file_proposal(&mut ledger, &request).expect("proposal");
    drop(ledger);
    app.refresh();
    let filed = proposals(&app).pop().expect("it waits");
    for size in [(160, 48), (120, 36), (80, 24)] {
        app.decide = Default::default();
        app.decide_on(&filed);
        frame(&mut app, size);
        if size.0 < 100 {
            press(&mut app, KeyCode::Enter);
        }
        let text = frame(&mut app, size);
        for part in ["If you accept", "It rests on"] {
            assert!(text.contains(part), "{part} at {size:?}\n{text}");
        }
    }
    let state = (0..300).map(|_| {
        press(&mut app, KeyCode::Down);
        frame(&mut app, (80, 24))
    });
    assert!(state.into_iter().any(|t| t.contains("The very end")));
}

#[test]
fn an_approval_waits_until_its_hash_was_on_screen() {
    for (id, size) in [("a1", (40, 12)), ("r1", (40, 12)), ("r1", (80, 14))] {
        let (_demo, mut app) = demo();
        frame(&mut app, size);
        app.decide_on(id);
        press(&mut app, KeyCode::Enter);
        wait(&mut app, 0.6);
        let hash = app
            .snap
            .asks
            .iter()
            .find_map(|a| match a {
                Ask::Approval(a) if a.id() == id => Some(a.digest().to_string()),
                _ => None,
            })
            .expect("approval");
        let shows = |text: &str| squeeze(text).contains(&hash);
        assert!(
            !shows(&frame(&mut app, size)),
            "{id} {size:?} proves nothing"
        );
        press(&mut app, KeyCode::Char('a'));
        assert!(app.armed.is_none(), "{id} {size:?}");
        let text = frame(&mut app, size);
        assert!(shows(&text), "{id} {size:?}\n{text}");
        press(&mut app, KeyCode::Char('a'));
        assert!(app.armed.is_some(), "{id} {size:?}");
    }
}

#[test]
fn blocked_checks_of_the_judge_are_one_row_and_the_arrows_pass_it() {
    let (demo, mut app) = demo();
    for id in ["q90", "q91"] {
        let asked = json!({
            "id": id, "kind": "break", "statement": "secret", "class": "private",
            "origin": "owner", "goal": demo_goal(&demo.home), "base": "b1",
            "card_allowance": 3, "pool": "p",
        });
        append(&demo.home, "question.created", "owner", asked);
        let blocked = json!({ "id": id, "state": "blocked", "reason": "failed" });
        append(&demo.home, "question.changed", "supervisor", blocked);
    }
    app.refresh();
    let keys: Vec<String> = app.snap.asks.iter().map(Ask::key).collect();
    let blind = |k: &&String| k.starts_with("alert:question_blocked");
    assert_eq!(keys.iter().filter(blind).count(), 1, "{keys:?}");
    frame(&mut app, SIZES[0]);
    for _ in &keys {
        press(&mut app, KeyCode::Char('j'));
    }
    assert!(!frame(&mut app, SIZES[0]).contains("secret"));
    press(&mut app, KeyCode::Enter);
    let text = frame(&mut app, SIZES[0]);
    assert!(text.contains("Which one is better?"), "{text}");
}

#[test]
fn while_one_answer_is_ready_the_others_are_not_drawn() {
    let (_demo, mut app) = demo();
    let text = show(&mut app, "pr1");
    assert!(text.contains("Decline"));
    press(&mut app, KeyCode::Char('a'));
    let text = frame(&mut app, SIZES[0]);
    assert!(
        text.contains("Accept") && !text.contains("Decline"),
        "{text}"
    );
}
