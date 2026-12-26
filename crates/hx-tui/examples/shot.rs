//! Headless frame capture: renders the real app into a buffer and prints the cells as JSON.
//!
//! `cargo run -p hx-tui --example shot -- 160x48 "4 <tick:1.5>" [more key scripts…]`
//!
//! Each script starts from a fresh demo app and prints one frame per line. In a script, spaces
//! separate tokens: a single character is a key press, and `<tick:S>`, `<enter>`, `<esc>`,
//! `<tab>`, `<space>`, `<left>`, `<right>`, `<up>`, `<down>`, `<pgdn>`, `<pgup>`, `<end>`,
//! `<ctrl-p>` and `<type:some_text>` (underscores become spaces) do what they say. `<frame>`
//! emits an intermediate frame, `<real>` drops the demo flag, and `<talking>` shows a message to
//! the strategist whose answer never comes. The home is the demo workspace, or `HX_SHOT_HOME` when set.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hx_tui::actions::Act;
use hx_tui::app::App;
use hx_tui::demo::DemoWorkspace;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use serde_json::json;

fn hex(c: Color, fallback: &str) -> String {
    match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Reset => fallback.to_string(),
        other => format!("{other:?}"),
    }
}

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn emit(term: &mut Terminal<TestBackend>, app: &mut App) {
    term.draw(|f| hx_tui::ui::render(f, app)).expect("draw");
    let buf = term.backend().buffer();
    let area = buf.area;
    let mut rows = Vec::new();
    for y in 0..area.height {
        let mut row = Vec::new();
        for x in 0..area.width {
            let c = &buf[(x, y)];
            let mut fg = hex(c.fg, "#e8e8e6");
            let mut bg = hex(c.bg, "#080808");
            if c.modifier.contains(Modifier::REVERSED) {
                std::mem::swap(&mut fg, &mut bg);
            }
            row.push(json!([
                c.symbol(),
                fg,
                bg,
                c.modifier.contains(Modifier::BOLD),
                c.modifier.contains(Modifier::DIM)
            ]));
        }
        rows.push(row);
    }
    println!("{}", serde_json::to_string(&rows).expect("json"));
}

fn main() {
    let mut args = std::env::args().skip(1);
    let size = args.next().unwrap_or_else(|| "160x48".into());
    let (w, h) = size.split_once('x').expect("WxH");
    let (w, h): (u16, u16) = (w.parse().expect("W"), h.parse().expect("H"));
    let mut scripts: Vec<String> = args.collect();
    if scripts.is_empty() {
        scripts.push("<tick:2>".into());
    }
    for script in scripts {
        let demo;
        let mut app = match std::env::var_os("HX_SHOT_HOME") {
            Some(home) => App::inline(home.into(), false),
            None => {
                demo = DemoWorkspace::create().expect("demo workspace");
                App::inline(demo.home.clone(), true)
            }
        };
        let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
        term.draw(|f| hx_tui::ui::render(f, &mut app))
            .expect("draw");
        for tok in script.split_whitespace() {
            let none = KeyModifiers::NONE;
            match tok {
                "<enter>" => press(&mut app, KeyCode::Enter, none),
                "<esc>" => press(&mut app, KeyCode::Esc, none),
                "<tab>" => press(&mut app, KeyCode::Tab, none),
                "<space>" => press(&mut app, KeyCode::Char(' '), none),
                "<left>" => press(&mut app, KeyCode::Left, none),
                "<right>" => press(&mut app, KeyCode::Right, none),
                "<up>" => press(&mut app, KeyCode::Up, none),
                "<down>" => press(&mut app, KeyCode::Down, none),
                "<pgdn>" => press(&mut app, KeyCode::PageDown, none),
                "<pgup>" => press(&mut app, KeyCode::PageUp, none),
                "<end>" => press(&mut app, KeyCode::End, none),
                "<ctrl-p>" => press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL),
                "<frame>" => emit(&mut term, &mut app),
                "<real>" => app.demo = false,
                "<talking>" => {
                    let text = "Which pool should we size next, and why?".to_string();
                    app.strategist.said(&text, app.now());
                    let act = Act::Talk {
                        goal: "g1".into(),
                        provider: "claude".into(),
                        text,
                    };
                    app.busy = Some((act, app.time));
                }
                t if t.starts_with("<tick:") => {
                    let secs: f64 = t[6..t.len() - 1].parse().expect("seconds");
                    for _ in 0..(secs * 30.0).round() as usize {
                        app.tick(1.0 / 30.0);
                    }
                }
                t if t.starts_with("<type:") => {
                    for ch in t[6..t.len() - 1].chars() {
                        let ch = if ch == '_' { ' ' } else { ch };
                        press(&mut app, KeyCode::Char(ch), none);
                    }
                }
                t => {
                    for ch in t.chars() {
                        press(&mut app, KeyCode::Char(ch), none);
                    }
                }
            }
            term.draw(|f| hx_tui::ui::render(f, &mut app))
                .expect("draw");
        }
        emit(&mut term, &mut app);
    }
}
