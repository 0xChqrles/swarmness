//! Goals that no single number describes: taste, the world, a feature, and one that nobody can
//! measure yet. The screens say what is true for each, and never draw a hill that nobody measured.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hx_tui::app::{App, View};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

#[allow(dead_code)]
#[path = "../examples/goals.rs"]
mod homes;

const SIZES: [(u16, u16); 4] = [(160, 48), (100, 30), (60, 20), (40, 12)];

fn homes_of(only: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("dir");
    homes::write(dir.path(), only).expect("homes");
    dir
}

fn open(dir: &Path, name: &str) -> App {
    let mut app = App::new(dir.join(name), false);
    app.tick(2.0);
    app
}

fn screen(app: &mut App, (w, h): (u16, u16)) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    t.draw(|f| hx_tui::ui::render(f, app)).expect("draw");
    let buf = t.backend().buffer().clone();
    let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..h).map(|y| row(y) + "\n").collect()
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// Every word of the screen, on one line.
fn words(app: &mut App, size: (u16, u16)) -> String {
    let out = screen(app, size);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_first_sentence_is_true_for_each_kind_of_goal() {
    let dir = homes_of(&["taste", "world", "feature", "finished", "draft", "planned"]);
    for (name, says) in [
        (
            "taste",
            "You preferred the newest version in 10 of 12 blind pairs.",
        ),
        ("world", "2,519 subscribers, 2,481 to go."),
        ("feature", "3 kept so far, 2 to try."),
        ("finished", "1 kept so far, nothing left to try."),
        (
            "draft",
            "2 agents are working out how to tell when this is done.",
        ),
        (
            "planned",
            "2 plans to tell when this is done wait: pick one.",
        ),
    ] {
        let mut app = open(dir.path(), name);
        for size in SIZES {
            let said = words(&mut app, size);
            assert!(said.contains(says), "{name} {size:?}\n{said}");
            for never in ["pool", "hill", "what is left is not known"] {
                assert!(!said.contains(never), "{name} says {never}\n{said}");
            }
        }
    }
}

#[test]
fn a_result_is_worth_what_its_own_judge_counts() {
    let dir = homes_of(&["taste", "world", "feature"]);
    for (name, worth, page) in [
        (
            "taste",
            "preferred 83 %",
            "of pairs prefer it, give or take 14",
        ),
        ("world", "+12 follows", "follows, give or take 4.4"),
        (
            "feature",
            "+0.2 share of checks",
            "share of checks, give or take",
        ),
    ] {
        let mut app = open(dir.path(), name);
        for view in [View::Range, View::Feed] {
            app.go(view);
            app.tick(1.0);
            assert!(
                words(&mut app, (160, 48)).contains(worth),
                "{name} {view:?}"
            );
        }
        press(&mut app, KeyCode::Enter);
        let said = words(&mut app, (160, 48));
        assert!(said.contains(page), "{name}\n{said}");
    }
}

#[test]
fn two_goals_never_share_a_screen_or_a_scale() {
    let dir = homes_of(&["two"]);
    let mut app = open(dir.path(), "two");
    let said = words(&mut app, (160, 48));
    assert!(said.contains("Vary the length of the stories"), "{said}");
    assert!(
        !said.contains("follows") && !said.contains("readers left"),
        "{said}"
    );
}

#[test]
fn a_plan_can_be_read_before_it_is_chosen() {
    let dir = homes_of(&["planned"]);
    let mut app = open(dir.path(), "planned");
    screen(&mut app, (100, 30));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.view, View::Decide);
    app.tick(1.0);
    let said = words(&mut app, (160, 48));
    for part in [
        "Plan m1, by claude.",
        "Plan m2, by gpt.",
        "Done when",
        "It cannot see: Whether the code is easy to read.",
        "hx judge adopt m1",
    ] {
        assert!(said.contains(part), "missing {part}\n{said}");
    }
    // Its work was the plan: nobody failed to measure it.
    app.go(View::Legs);
    screen(&mut app, (100, 30));
    press(&mut app, KeyCode::Enter);
    let said = words(&mut app, (100, 30));
    assert!(
        said.contains("wrote a plan") && !said.contains("not measured"),
        "{said}"
    );
}

#[test]
fn a_goal_that_waits_for_a_plan_asks_nothing_and_promises_nothing() {
    let dir = homes_of(&["draft"]);
    let mut app = open(dir.path(), "draft");
    assert!(app.snap.asks.is_empty(), "{:?}", app.snap.asks);
    app.go(View::Strategist);
    app.tick(1.0);
    let said = words(&mut app, (160, 48));
    assert!(
        said.contains("nothing can be measured before there is a judge"),
        "{said}"
    );
    assert!(!said.contains("measuring is open"), "{said}");
}

#[test]
fn every_screen_of_every_goal_fits_the_smallest_terminal() {
    let dir = homes_of(&[]);
    for name in [
        "taste", "world", "feature", "draft", "planned", "finished", "two",
    ] {
        let mut app = open(dir.path(), name);
        for view in View::ALL {
            app.go(view);
            app.tick(1.0);
            for size in SIZES {
                screen(&mut app, size);
            }
            for code in [KeyCode::End, KeyCode::Home, KeyCode::Down, KeyCode::Enter] {
                press(&mut app, code);
                screen(&mut app, (40, 12));
            }
            app.overlays.clear();
        }
    }
}
