//! The first screen: one sentence, the landscape, and one line about the hill in front.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hx_core::Ledger;
use hx_tui::app::{App, Intent, Overlay, View};
use hx_tui::demo::DemoWorkspace;
use hx_tui::theme;
use hx_tui::viz::terrain;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

const SIZES: [(u16, u16); 5] = [(160, 48), (120, 36), (80, 24), (60, 20), (40, 12)];

fn demo() -> (DemoWorkspace, App) {
    let ws = DemoWorkspace::create().unwrap();
    let mut app = App::inline(ws.home.clone(), true);
    app.motion = false;
    app.tick(0.2);
    (ws, app)
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    app.tick(0.2);
}

fn picture(app: &mut App, (w, h): (u16, u16)) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| hx_tui::ui::render(f, app)).unwrap();
    term.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    let area = buf.area;
    (0..area.height)
        .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn screen(app: &mut App, size: (u16, u16)) -> String {
    rows(&picture(app, size)).join("\n")
}

/// The words of the body: no header, no footer, nothing that is only dots.
fn words(app: &mut App, size: (u16, u16)) -> Vec<String> {
    let rows = rows(&picture(app, size));
    let body = rows[1..rows.len() - 1].join(" ");
    body.split(|c: char| c.is_whitespace() || ('\u{2800}'..='\u{28FF}').contains(&c))
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(str::to_string)
        .collect()
}

fn pool(app: &App, key: &str) -> usize {
    let pools = &app.snap.landscape.pools;
    pools.iter().position(|p| p.key == key).unwrap()
}

#[test]
fn it_says_little_and_says_it_at_every_size() {
    let (_ws, mut app) = demo();
    let said = words(&mut app, (160, 48));
    assert!(said.len() <= 45, "{} words: {said:?}", said.len());
    for size in SIZES {
        let said = words(&mut app, size).join(" ");
        assert!(
            said.contains("3 real gains since you left, one of them a surprise."),
            "{size:?} {said}"
        );
        assert!(said.contains("hot ring"), "{size:?} {said}");
        assert!(said.contains("+0.68 won"), "{size:?} {said}");
    }
    app.seen = None;
    let said = words(&mut app, (160, 48)).join(" ");
    assert!(said.contains("7 of 12 pools have a gain, 8 have more to give."));
    assert!(said.contains("scratch align nothing won yet, at most +0.94 there"));
}

#[test]
fn a_surprise_is_seen_on_its_hill_and_on_its_name() {
    let (_ws, mut app) = demo();
    let buf = picture(&mut app, (160, 48));
    let marked = |c: &ratatui::buffer::Cell| c.fg == theme::SURPRISE;
    let stars = buf
        .content
        .iter()
        .filter(|c| marked(c) && c.symbol() == "✦");
    assert_eq!(stars.count(), 1);
    assert!(buf.content.iter().filter(|c| marked(c)).count() > 10);
}

#[test]
fn every_hill_can_be_reached_and_is_named_in_words() {
    let (_ws, mut app) = demo();
    let land = app.snap.landscape.clone();
    let known = land.known(land.records.len());
    for size in SIZES {
        for _ in 0..land.pools.len() {
            press(&mut app, KeyCode::Left);
        }
        let mut seen = vec![app.range.pool.clone().unwrap()];
        loop {
            let key = seen.last().unwrap().clone();
            let i = pool(&app, &key);
            let text = screen(&mut app, size);
            let name = key.replace('_', " ");
            // On its hill and in the line, or in the line alone where there is no room.
            assert!(text.contains(&name), "{name} {size:?}\n{text}");
            if size.0 >= 80 {
                assert_eq!(text.matches(&name).count(), 2, "{name} {size:?}\n{text}");
            }
            let closed = known[i].closed_by.is_some();
            assert_eq!(text.contains("Closed: "), closed, "{text}");
            let left = known[i]
                .left()
                .filter(|l| *l > 0.0 && known[i].won.is_some());
            if let Some(left) = left {
                assert!(text.contains(&format!("about +{left:.2} left")), "{text}");
            }
            assert_eq!(text.contains("sealed until"), land.pools[i].withheld);
            press(&mut app, KeyCode::Right);
            if app.range.pool.as_deref() == Some(&key) {
                break;
            }
            seen.push(app.range.pool.clone().unwrap());
        }
        assert_eq!(seen.len(), land.pools.len());
        let places: Vec<f64> = seen
            .iter()
            .map(|k| terrain::across(pool(&app, k)))
            .collect();
        assert!(places.is_sorted(), "left to right as drawn");
    }
}

#[test]
fn up_and_down_go_by_what_is_left_and_enter_opens_the_best_record() {
    let (_ws, mut app) = demo();
    let total = app.snap.landscape.records.len();
    let known = app.snap.landscape.known(total);
    for _ in 0..known.len() {
        press(&mut app, KeyCode::Up);
    }
    assert_eq!(app.range.pool.as_deref(), Some("scratch_align"));
    let mut before = f64::INFINITY;
    for _ in 0..8 {
        let left = known[pool(&app, app.range.pool.as_ref().unwrap())].left();
        assert!(left.unwrap() > 0.0 && left.unwrap() <= before);
        before = left.unwrap();
        press(&mut app, KeyCode::Down);
    }
    app.range.pool = Some("cache_tiling".to_string());
    let best = known[pool(&app, "cache_tiling")].won.clone().unwrap().2;
    press(&mut app, KeyCode::Enter);
    let Some(Overlay::Record(page)) = app.overlays.last() else {
        panic!("no page");
    };
    assert_eq!(page.id(), best);
}

#[test]
fn a_replay_shows_its_date_and_any_key_ends_it() {
    let (_ws, mut app) = demo();
    assert!(!screen(&mut app, (120, 36)).contains('─'));
    for key in [
        KeyCode::Esc,
        KeyCode::Char(' '),
        KeyCode::Right,
        KeyCode::Char('2'),
    ] {
        app.go(View::Range);
        app.range.pool = None;
        press(&mut app, KeyCode::Char(' '));
        for _ in 0..20 {
            app.tick(0.2);
        }
        assert!(app.range.playing);
        for size in SIZES {
            let text = screen(&mut app, size);
            assert!(text.contains('─') && !text.contains("since you left"));
        }
        press(&mut app, key);
        assert!(app.range.back.is_none() && !app.range.playing, "{key:?}");
        assert_eq!(app.range.pool.is_some(), key == KeyCode::Right);
        assert_eq!(app.view == View::Feed, key == KeyCode::Char('2'));
    }
}

#[test]
fn a_replay_survives_a_record_from_a_clock_that_was_ahead() {
    let (_ws, mut app) = demo();
    let late = app.now() + 1e8;
    for r in app.snap.landscape.records.iter_mut().skip(1) {
        r.at = late;
    }
    press(&mut app, KeyCode::Char(','));
    screen(&mut app, (120, 36));
}

#[test]
fn a_replay_survives_a_record_that_is_withdrawn() {
    let (_ws, mut app) = demo();
    press(&mut app, KeyCode::Char(','));
    let total = app.snap.landscape.records.len();
    app.snap.landscape.records.truncate(total - 2);
    app.tick(0.1);
    screen(&mut app, (120, 36));
    assert_eq!(app.range.back, None, "back to now");
}

#[test]
fn an_empty_ledger_says_what_will_come_and_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    drop(Ledger::open(dir.path()).unwrap());
    let mut app = App::inline(dir.path().to_path_buf(), false);
    for size in SIZES {
        let said = words(&mut app, size).join(" ");
        assert!(said.contains("There is no goal yet."), "{said}");
        assert!(said.contains("hx goal new goal.toml"), "{size:?} {said}");
        for code in [
            KeyCode::Right,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Char(' '),
        ] {
            press(&mut app, code);
        }
    }
    assert!(app.overlays.is_empty() && app.range.pool.is_none());
    assert!(!app
        .hits()
        .iter()
        .any(|(_, i)| matches!(i, Intent::Select(_))));
}
