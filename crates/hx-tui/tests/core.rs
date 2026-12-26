//! What holds on every screen: nothing is written by accident, nothing typed is lost, the ledger
//! is only read, and what is sealed stays sealed.

use std::fs;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use hx_bench::supervisor::SupervisorLock;
use hx_core::Ledger;
use hx_tui::actions::Act;
use hx_tui::app::{App, Intent, Overlay, Purpose, Tone, View};
use hx_tui::demo::DemoWorkspace;
use ratatui::backend::TestBackend;
use ratatui::Terminal;

const SIZES: [(u16, u16); 6] = [(160, 48), (120, 36), (80, 24), (60, 20), (40, 12), (20, 5)];

fn demo() -> (DemoWorkspace, App) {
    let ws = DemoWorkspace::create().unwrap();
    let app = App::inline(ws.home.clone(), true);
    (ws, app)
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn screen(app: &mut App, (w, h): (u16, u16)) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| hx_tui::ui::render(f, app)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
        .collect()
}

fn events(home: &std::path::Path) -> String {
    fs::read_to_string(home.join("ledger").join("events.jsonl")).unwrap()
}

fn staged(home: &std::path::Path) -> i64 {
    let ledger = Ledger::open_read_only(home).unwrap();
    let count = "SELECT COUNT(*) FROM proposal WHERE state = 'staged'";
    ledger
        .connection()
        .query_row(count, [], |r| r.get(0))
        .unwrap()
}

#[test]
fn every_view_draws_at_every_size_with_and_without_motion() {
    let (_ws, mut app) = demo();
    for motion in [true, false] {
        app.motion = motion;
        for view in View::ALL {
            app.go(view);
            for size in SIZES {
                for _ in 0..3 {
                    app.tick(0.2);
                    screen(&mut app, size);
                }
            }
        }
    }
    for key in ['?', ':', '!', 'S'] {
        press(&mut app, KeyCode::Char(key));
        assert_eq!(app.overlays.len(), 1);
        for size in SIZES {
            screen(&mut app, size);
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.overlays.is_empty(), "Esc closes what {key} opened");
    }
}

#[test]
fn looking_never_writes() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    for view in View::ALL {
        app.go(view);
        for code in [
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::PageDown,
            KeyCode::PageUp,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Char('j'),
            KeyCode::Char('k'),
            KeyCode::Char('h'),
            KeyCode::Char('l'),
            KeyCode::Tab,
            KeyCode::BackTab,
        ] {
            app.go(view);
            for _ in 0..3 {
                press(&mut app, code);
                app.tick(0.2);
                screen(&mut app, (120, 36));
            }
        }
    }
    for digit in '1'..='6' {
        press(&mut app, KeyCode::Char(digit));
        assert_eq!(app.view, View::ALL[digit as usize - '1' as usize]);
    }
    app.refresh();
    assert_eq!(events(&ws.home), before);
}

#[test]
fn a_decision_needs_a_second_deliberate_key() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    let act = Act::AcceptProposal {
        id: "pr2".to_string(),
    };
    app.arm(act.clone());
    let shown = screen(&mut app, (120, 36));
    assert!(shown.contains("pr2"), "the footer names what Enter does");
    assert!(shown.contains("cancel"));

    // The same key press, or one held down, does not confirm.
    press(&mut app, KeyCode::Enter);
    assert_eq!(events(&ws.home), before);
    app.tick(0.2);
    let mut held = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    held.kind = KeyEventKind::Repeat;
    app.handle_key(held);
    held.kind = KeyEventKind::Release;
    app.handle_key(held);
    assert_eq!(events(&ws.home), before);

    // Esc, another key and time all let go of it.
    press(&mut app, KeyCode::Esc);
    assert!(app.armed.is_none());
    app.arm(act.clone());
    press(&mut app, KeyCode::Tab);
    assert!(app.armed.is_none());
    app.arm(act.clone());
    for _ in 0..60 {
        app.tick(0.2);
    }
    assert!(app.armed.is_none());
    assert_eq!(staged(&ws.home), 3);

    app.arm(act);
    app.tick(0.2);
    press(&mut app, KeyCode::Enter);
    assert_eq!(staged(&ws.home), 2);
    // What was armed is gone: more Enters accept nothing else.
    for _ in 0..5 {
        app.tick(0.2);
        press(&mut app, KeyCode::Enter);
    }
    assert_eq!(staged(&ws.home), 2);
    let ledger = Ledger::open_read_only(&ws.home).unwrap();
    let state: String = ledger
        .connection()
        .query_row("SELECT state FROM proposal WHERE id = 'pr2'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(state, "accepted");
    ledger.verify().unwrap();
}

#[test]
fn chords_are_not_the_letters_they_contain() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    for view in View::ALL {
        app.go(view);
        for c in "axodpeEtSmnR".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
            assert!(app.armed.is_none() && app.composer.is_none() && app.busy.is_none());
        }
        app.overlays.clear();
    }
    assert_eq!(events(&ws.home), before);
}

#[test]
fn a_paste_is_text_and_never_a_command() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    for view in View::ALL {
        app.go(view);
        app.paste("approve later\nq\ny\na\n");
        assert!(app.armed.is_none() && app.overlays.is_empty() && !app.quit);
    }
    app.compose(Purpose::Reject {
        proposal: "pr1".to_string(),
    });
    app.paste("too broad\nsplit it\u{1b}[2J");
    let (_, composer) = app.composer.as_ref().unwrap();
    assert!(composer.text().contains("too broad\nsplit it"));
    assert!(!composer.text().contains('\u{1b}'));
    assert_eq!(events(&ws.home), before);
}

#[test]
fn a_draft_survives_leaving_and_failing() {
    let (ws, mut app) = demo();
    let purpose = Purpose::Reject {
        proposal: "pr1".to_string(),
    };
    app.compose(purpose.clone());
    typed(&mut app, "too broad");
    press(&mut app, KeyCode::Esc);
    app.go(View::System);
    app.compose(purpose.clone());
    assert_eq!(app.composer.as_ref().unwrap().1.text(), "too broad");

    // Someone else rejected it meanwhile: the refusal is shown and the words are kept.
    let mut ledger = Ledger::open(&ws.home).unwrap();
    hx_core::reject_proposal(&mut ledger, "pr1", None, "owner").unwrap();
    drop(ledger);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.note.as_ref().unwrap().tone, Tone::Fail);
    assert_eq!(app.draft(&purpose).unwrap().text(), "too broad");
}

#[test]
fn a_live_supervisor_is_asked_and_its_silence_is_reported() {
    let (ws, mut app) = demo();
    let lock = SupervisorLock::acquire(&ws.home).unwrap();
    let before = events(&ws.home);
    app.refresh();
    assert_eq!(events(&ws.home), before, "reading needs no lock");
    let outbox = ws.home.join("control").join("outbox");
    let asked = std::thread::scope(|s| {
        let watcher = s.spawn(|| {
            for _ in 0..200 {
                let files = fs::read_dir(&outbox).map(|d| d.flatten().collect::<Vec<_>>());
                for f in files.unwrap_or_default() {
                    if let Ok(text) = fs::read_to_string(f.path()) {
                        if text.contains("fleet_max_legs") {
                            return true;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        });
        app.perform(Act::Fleet { max: 7 });
        watcher.join().unwrap()
    });
    assert!(asked, "the decision goes through control/outbox");
    let note = app.note.clone().unwrap();
    assert_eq!(note.tone, Tone::Fail);
    assert!(note.text.contains("withdrawn"), "{}", note.text);
    assert_eq!(events(&ws.home), before);
    assert_eq!(fs::read_dir(&outbox).unwrap().count(), 0);
    drop(lock);
}

#[test]
fn a_failed_read_keeps_the_last_picture_and_says_how_old_it_is() {
    let (ws, mut app) = demo();
    let legs = app.snap.legs.len();
    assert!(legs > 0);
    let ledger = ws.home.join("ledger");
    let aside = ws.home.join("ledger-aside");
    fs::rename(&ledger, &aside).unwrap();
    fs::create_dir(&ledger).unwrap();
    fs::write(ledger.join("events.jsonl"), "not json\n").unwrap();
    app.refresh();
    assert!(app.stale.is_some());
    assert_eq!(app.snap.legs.len(), legs);
    assert!(screen(&mut app, (120, 36)).contains("last picture is"));
    fs::remove_dir_all(&ledger).unwrap();
    fs::rename(&aside, &ledger).unwrap();
    app.refresh();
    assert!(app.stale.is_none());
}

#[test]
fn a_stop_shows_on_every_screen() {
    let (ws, mut app) = demo();
    press(&mut app, KeyCode::Char('S'));
    press(&mut app, KeyCode::Char('y'));
    assert!(ws.home.join("STOP").exists());
    for view in View::ALL {
        app.go(view);
        for size in SIZES {
            assert!(
                screen(&mut app, size).contains("STOPPED"),
                "{view:?} {size:?}"
            );
        }
    }
}

#[test]
fn sealed_results_are_counted_and_never_shown() {
    let (_ws, app) = demo();
    assert!(app.snap.sealed > 0, "the demo has something to hide");
    let sealed: Vec<String> = app
        .snap
        .legs
        .iter()
        .filter(|l| l.sealed)
        .map(|l| l.id.clone())
        .collect();
    assert!(!sealed.is_empty());
    for leg in app.snap.legs.iter().filter(|l| l.sealed) {
        assert!(leg.verdicts.is_empty(), "{}", leg.id);
    }
    for item in &app.snap.feed {
        let about = item.details["leg"].as_str().unwrap_or(&item.record_id);
        assert!(!sealed.iter().any(|id| id == about), "{}", item.record_id);
    }
    let withheld: Vec<&str> = app
        .snap
        .landscape
        .pools
        .iter()
        .filter(|p| p.withheld)
        .map(|p| p.key.as_str())
        .collect();
    assert!(!withheld.is_empty());
    let last = app.snap.landscape.records.len();
    for (pool, known) in app
        .snap
        .landscape
        .pools
        .iter()
        .zip(app.snap.landscape.known(last))
    {
        assert!(!pool.withheld || known.won.is_none(), "{}", pool.key);
    }
}

#[test]
fn the_past_can_be_played_back_and_ends_at_now() {
    let (_ws, mut app) = demo();
    let total = app.snap.landscape.records.len();
    press(&mut app, KeyCode::Char(','));
    assert_eq!(app.range.back, Some(total - 1));
    press(&mut app, KeyCode::Char('.'));
    assert_eq!(app.range.back, None);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.range.back, Some(0));
    assert!(screen(&mut app, (120, 36)).contains("Before the first record"));
    for _ in 0..(total * 5) {
        app.tick(0.2);
    }
    assert_eq!(app.range.back, None);
    assert!(!app.range.playing);
    let gains = |app: &App, n| -> f64 {
        let known = app.snap.landscape.known(n);
        known.iter().map(|k| k.gain()).sum()
    };
    assert_eq!(gains(&app, 0), 0.0);
    assert!(gains(&app, total) > 0.0);
}

#[test]
fn clicks_do_what_is_drawn_and_an_overlay_covers_what_is_under_it() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    screen(&mut app, (120, 36));
    let click = |app: &mut App, at: (u16, u16)| {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: at.0,
            row: at.1,
            modifiers: KeyModifiers::NONE,
        });
    };
    let tab = |app: &App, view| {
        app.hits()
            .iter()
            .find(|(_, i)| *i == Intent::Go(view))
            .map(|(r, _)| (r.x, r.y))
    };
    let at = tab(&app, View::Legs).unwrap();
    click(&mut app, at);
    assert_eq!(app.view, View::Legs);

    // A pool is selected by its hill, then opened.
    app.go(View::Range);
    app.tick(0.2);
    screen(&mut app, (120, 36));
    let hill = app
        .hits()
        .iter()
        .find_map(|(r, i)| matches!(i, Intent::Select(_)).then_some((r.x, r.y)))
        .unwrap();
    click(&mut app, hill);
    assert!(app.range.pool.is_some());

    app.overlays.push(Overlay::Stop {
        clear: false,
        since: 0.0,
    });
    screen(&mut app, (120, 36));
    assert!(tab(&app, View::Legs).is_none(), "the tabs are out of reach");
    click(&mut app, (0, 35));
    assert!(app.overlays.is_empty());
    assert!(!app.is_stopped());
    assert_eq!(events(&ws.home), before);
}

#[test]
fn a_new_gain_is_announced_once_the_judge_has_ruled_and_not_before() {
    let (ws, mut app) = demo();
    assert!(app.moment.is_none(), "old results are not news");
    let mut told = Vec::new();
    for _ in 0..6 {
        app.demo_tick();
        for size in SIZES {
            screen(&mut app, size);
        }
        if let Some(m) = &app.moment {
            told.push((m.id.clone(), m.surprise));
        } else if let Some(leg) = app.snap.leg("l4").filter(|l| !l.is_live()) {
            assert!(leg.sealed || leg.verdicts.len() == 1);
        }
        for _ in 0..40 {
            app.tick(0.2);
        }
        assert!(app.moment.is_none());
    }
    let expected = [("v4".to_string(), false), ("v40".to_string(), true)];
    assert_eq!(told, expected);
    Ledger::open_read_only(&ws.home).unwrap().verify().unwrap();
}

#[test]
fn without_a_terminal_it_says_so() {
    // In a process of its own: the one that runs the tests may have a terminal.
    if std::env::var_os("HX_TEST_NO_TERMINAL").is_some() {
        let err = hx_tui::run_tui(hx_tui::TuiConfig::default()).unwrap_err();
        assert!(err.to_string().contains("hx status"));
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "without_a_terminal_it_says_so"])
        .env("HX_TEST_NO_TERMINAL", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && said.contains("1 passed"),
        "{said}"
    );
}

#[test]
fn an_untouched_screen_comes_to_rest() {
    let (_ws, mut app) = demo();
    app.tick(0.2);
    let awake = app.frame_rate();
    for _ in 0..150 {
        app.tick(0.2);
    }
    assert!(app.frame_rate() < awake);
    let still = app.ambient;
    app.tick(0.2);
    assert_eq!(app.ambient, still);
    press(&mut app, KeyCode::Right);
    app.tick(0.2);
    assert!(app.ambient > still);
}

fn until(app: &mut App, what: impl Fn(&App) -> bool) {
    for _ in 0..1200 {
        if what(app) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.tick(0.01);
    }
    panic!("it never came");
}

#[test]
fn a_stop_waits_for_nothing() {
    let ws = DemoWorkspace::create().unwrap();
    let _lock = SupervisorLock::acquire(&ws.home).unwrap();
    let mut app = App::new(ws.home.clone(), true);
    app.perform(Act::Fleet { max: 4 });
    assert!(app.busy.is_some());
    press(&mut app, KeyCode::Char('S'));
    press(&mut app, KeyCode::Char('y'));
    assert!(ws.home.join("STOP").exists(), "before any answer");
    app.tick(0.1);
    assert!(screen(&mut app, (120, 36)).contains("STOP is in place"));

    // Another act has to wait, and says so. Its text stays where it was.
    app.compose(Purpose::Reject {
        proposal: "pr1".to_string(),
    });
    typed(&mut app, "not now");
    press(&mut app, KeyCode::Enter);
    assert!(app.composer.is_some());
    assert!(app.note.as_ref().unwrap().text.contains("One thing"));
}

#[test]
fn an_unconfirmed_stop_is_not_called_undone() {
    let (ws, mut app) = demo();
    let _lock = SupervisorLock::acquire(&ws.home).unwrap();
    app.perform(Act::Stop);
    let note = app.note.clone().unwrap();
    assert_eq!(note.tone, Tone::Fail);
    assert!(note.text.starts_with("STOP is in place"), "{}", note.text);
}

#[test]
fn the_question_on_screen_is_the_one_that_is_answered() {
    let (ws, mut app) = demo();
    press(&mut app, KeyCode::Char('S'));
    assert!(screen(&mut app, (120, 36)).contains("Stop everything?"));
    // Someone else stops it in between.
    hx_bench::supervisor::write_stop_file(&ws.home).unwrap();
    assert!(screen(&mut app, (120, 36)).contains("Stop everything?"));
    press(&mut app, KeyCode::Char('y'));
    assert!(app.is_stopped());
}

#[test]
fn an_enter_held_down_confirms_nothing() {
    let (ws, mut app) = demo();
    app.go(View::System);
    screen(&mut app, (120, 36));
    let before = events(&ws.home);
    press(&mut app, KeyCode::Enter);
    app.tick(0.7);
    press(&mut app, KeyCode::Enter);
    assert!(
        app.armed.is_some(),
        "the first row opens the lease, then gets one ready"
    );
    app.tick(0.4);
    for _ in 0..100 {
        press(&mut app, KeyCode::Enter);
        app.tick(0.033);
    }
    assert_eq!(events(&ws.home), before);
    app.tick(0.7);
    press(&mut app, KeyCode::Enter);
    assert_ne!(events(&ws.home), before);
}

#[test]
fn what_is_armed_does_not_outlive_an_absence() {
    let (_ws, mut app) = demo();
    let act = Act::AcceptProposal {
        id: "pr1".to_string(),
    };
    app.arm(act.clone());
    app.tick(3600.0);
    assert!(app.armed.is_none(), "a suspended terminal");
    app.arm(act);
    for _ in 0..11 {
        app.tick(1.0);
    }
    assert!(app.armed.is_none(), "a window that draws once a second");
}

#[test]
fn an_escape_read_together_with_a_letter_is_an_escape() {
    let (_ws, mut app) = demo();
    press(&mut app, KeyCode::Char('S'));
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT));
    assert!(app.overlays.is_empty() && !app.is_stopped());
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT));
    assert!(!app.quit);
}

#[test]
fn leaving_waits_for_the_answer_and_a_second_time_it_does_not() {
    let ws = DemoWorkspace::create().unwrap();
    let mut app = App::new(ws.home.clone(), true);
    app.perform(Act::Pause);
    press(&mut app, KeyCode::Char('q'));
    assert!(!app.quit);
    until(&mut app, |a| a.quit);
    assert!(events(&ws.home).lines().last().unwrap().contains("control"));

    let _lock = SupervisorLock::acquire(&ws.home).unwrap();
    let mut app = App::new(ws.home.clone(), true);
    app.perform(Act::Fleet { max: 4 });
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::Char('q'));
    assert!(app.quit);
}

#[test]
fn text_stays_with_the_record_it_was_written_for() {
    let (_ws, mut app) = demo();
    app.go(View::Decide);
    app.decide_on("pr1");
    let purpose = Purpose::Reject {
        proposal: "pr1".to_string(),
    };
    app.compose(purpose.clone());
    typed(&mut app, "too broad");
    app.follow(Intent::Select("pr2".to_string()));
    assert!(app.composer.is_none());
    assert_eq!(app.draft(&purpose).unwrap().text(), "too broad");

    // A click on a control does what the control says, and types nothing.
    app.go(View::Strategist);
    app.compose(Purpose::Talk);
    typed(&mut app, "hello");
    app.follow(Intent::Press(KeyCode::Char('?')));
    assert!(app.composer.is_none() && app.overlays.len() == 1);
    assert_eq!(app.draft(&Purpose::Talk).unwrap().text(), "hello");
}

#[test]
fn a_double_click_is_one_click() {
    let (ws, mut app) = demo();
    let act = Intent::Arm(Box::new(Act::AcceptProposal {
        id: "pr1".to_string(),
    }));
    app.follow(act.clone());
    app.tick(0.25);
    app.follow(act.clone());
    assert_eq!(staged(&ws.home), 3);
    app.tick(0.5);
    app.follow(act);
    assert_eq!(staged(&ws.home), 2);
}

#[test]
fn a_ledger_that_was_never_read_is_not_an_empty_one() {
    let ws = DemoWorkspace::create().unwrap();
    let ledger = ws.home.join("ledger");
    fs::write(ledger.join("events.jsonl"), "not json\n").unwrap();
    let _ = fs::remove_file(ledger.join("view.sqlite"));
    let mut app = App::inline(ws.home.clone(), true);
    for size in &SIZES[..5] {
        let shown = screen(&mut app, *size);
        assert!(shown.contains("could not be read"), "{shown}");
        assert!(!shown.contains("Nothing") && !shown.contains("No ledger yet"));
    }
    app.arm(Act::Pause);
    assert!(app.armed.is_none());

    // One that goes away leaves its last picture.
    let (ws, mut app) = demo();
    fs::remove_dir_all(ws.home.join("ledger")).unwrap();
    app.refresh();
    assert!(app.stale.is_some() && !app.snap.legs.is_empty());
}

#[test]
fn the_first_picture_is_waited_for_in_words() {
    let ws = DemoWorkspace::create().unwrap();
    let mut app = App::open_home(ws.home.clone(), false);
    assert!(screen(&mut app, (120, 36)).contains("Reading the ledger"));
    until(&mut app, |a| !a.opening);
    assert!(screen(&mut app, (120, 36)).contains("1 Goal"));
}

#[test]
fn what_enter_will_do_is_never_cut() {
    let (_ws, mut app) = demo();
    let goal = "g1".to_string();
    let acts = [
        Act::Lease { hours: 12 },
        Act::StrategistMode {
            goal: goal.clone(),
            mode: hx_core::StrategistMode::File,
        },
        Act::StrategistRestart {
            goal,
            provider: "claude".to_string(),
        },
        Act::SlotShare {
            slot: "claude:1".to_string(),
            pct: 90.0,
        },
        Act::ClearStop,
    ];
    for act in acts {
        for size in &SIZES[..5] {
            app.arm(act.clone());
            let shown = screen(&mut app, *size);
            for word in act.consequence().split_whitespace() {
                assert!(shown.contains(word), "{word} at {size:?}\n{shown}");
            }
            assert!(shown.contains("esc cancel"));
        }
    }
}

#[test]
fn results_are_said_in_words() {
    let (_ws, mut app) = demo();
    for act in [Act::Lease { hours: 12 }, Act::Pause, Act::Resume, Act::Stop] {
        app.perform(act);
        let note = app.note.clone().unwrap();
        assert_eq!(note.tone, Tone::Done);
        for raw in ["+00:00", "T0", "T1", "file", "supervisor"] {
            assert!(!note.text.contains(raw), "{}", note.text);
        }
    }
}

#[test]
fn every_view_is_one_click_away_on_the_smallest_screen() {
    let (_ws, mut app) = demo();
    for from in View::ALL {
        app.go(from);
        screen(&mut app, (40, 12));
        for to in View::ALL {
            let is_there = |(r, i): &(ratatui::layout::Rect, Intent)| {
                *i == Intent::Go(to) && r.width > 0 && r.right() <= 40
            };
            assert!(app.hits().iter().any(is_there), "{from:?} to {to:?}");
        }
    }
}

#[test]
fn the_wheel_moves_through_a_list() {
    let (_ws, mut app) = demo();
    app.go(View::Feed);
    screen(&mut app, (120, 36));
    let first = hx_tui::ui::focused_id(&app);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 60,
        row: 12,
        modifiers: KeyModifiers::NONE,
    });
    screen(&mut app, (120, 36));
    assert!(first.is_some() && hx_tui::ui::focused_id(&app) != first);
}
