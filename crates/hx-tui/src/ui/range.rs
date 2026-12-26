//! The goal, for one that has hills: are we getting anywhere, and where is there still something to win?
//!
//! Every hill is a pool. Its height is a measured ceiling, its lit part is gain already won, and
//! the sea around it is as rough as the instrument's own error. The ledger only grows, so the
//! whole thing can be played back.

use chrono::{Local, TimeZone};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::app::{App, Intent, View};
use crate::fx;
use crate::kit::{
    bold, clear, column, hairline, ink, level, line, paragraph, spans, Cursor, SEALED,
};
use crate::landscape::{Fact, Known, Record};
use crate::text::{count, cut, plain, signed, width};
use crate::theme::{self, heat};
use crate::ui::welcome::NEW_GOAL;
use crate::ui::{goal, headline, held_up, page, Hint};
use crate::viz::canvas::Canvas;
use crate::viz::terrain::{self, Hill, Scene, Summit};

/// Cells that the name of a pool may take.
const LONGEST: usize = 24;

#[derive(Debug, Clone, Default)]
pub struct State {
    /// Key of the pool the owner chose. Until then the one the sentence is about is in front.
    pub pool: Option<String>,
    /// Number of records shown while looking back. `None` is now.
    pub back: Option<usize>,
    pub playing: bool,
    next_step: f64,
    /// `(height, won)` of each hill as drawn, on its way to the true value.
    shown: Vec<(f64, f64)>,
    moving: bool,
    /// The chosen line, where the goal has no hill and is a list.
    pub(super) cursor: Cursor,
}

impl State {
    pub fn is_moving(&self) -> bool {
        self.moving || self.playing
    }
}

/// Eases the hills and plays the history.
pub fn tick(app: &mut App, dt: f64) {
    let total = app.snap.landscape.records.len();
    if app.view != View::Range {
        end_replay(app);
    }
    let state = &mut app.range;
    // A record can be withdrawn while the owner looks back.
    state.back = state.back.filter(|n| *n < total);
    if state.playing && app.time >= state.next_step {
        state.next_step = app.time + 0.42;
        state.back = state.back.map(|n| n + 1).filter(|n| *n < total);
        state.playing = state.back.is_some();
    }
    let known = app.snap.landscape.known(state.back.unwrap_or(total));
    state.shown.resize(known.len(), (0.0, 0.0));
    let pull = if app.motion {
        1.0 - (-dt * 6.5).exp()
    } else {
        1.0
    };
    state.moving = false;
    for (shown, k) in state.shown.iter_mut().zip(&known) {
        for (v, to) in [(&mut shown.0, k.height()), (&mut shown.1, k.gain())] {
            *v += (to - *v) * pull;
            if (to - *v).abs() < 0.002 {
                *v = to;
            } else {
                state.moving = true;
            }
        }
    }
}

pub fn hints(app: &App) -> Vec<Hint> {
    if goal::is_shown(app) {
        return goal::hints(app);
    }
    let land = &app.snap.landscape;
    if app.range.back.is_some() {
        return vec![("esc", "back to now")];
    }
    let mut list = Vec::new();
    if !land.pools.is_empty() {
        list.extend([("←→", "move"), ("⏎", "open")]);
    }
    if !land.records.is_empty() {
        list.push(("space", "replay"));
    }
    list
}

/// The record that Enter opens.
pub fn focused(app: &App) -> Option<String> {
    if goal::is_shown(app) {
        return app.range.cursor.id().map(str::to_string);
    }
    let land = &app.snap.landscape;
    let i = in_front(app)?;
    let known = land.known(land.records.len()).swap_remove(i);
    let asked = || land.records.iter().rev().find(|r| r.pool == i);
    let best = known.won.or(known.price).map(|b| b.2);
    best.or_else(|| asked().map(|r| r.id.clone()))
}

pub fn select(app: &mut App, id: &str) {
    if goal::is_shown(app) {
        return goal::select(app, id);
    }
    end_replay(app);
    if app.range.pool.as_deref() == Some(id) {
        open(app);
    } else {
        app.range.pool = Some(id.to_string());
    }
}

fn open(app: &mut App) {
    if let Some(id) = focused(app) {
        app.open(&id);
    }
}

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    if goal::is_shown(app) {
        return goal::key(app, key);
    }
    let total = app.snap.landscape.records.len();
    if let KeyCode::Char(c @ (',' | '.')) = key.code {
        let at = app.range.back.unwrap_or(total);
        let to = if c == ',' {
            at.saturating_sub(1)
        } else {
            at + 1
        };
        app.range.back = Some(to).filter(|n| *n < total);
        app.range.playing = false;
        return true;
    }
    // Any other key ends the replay, and does what it always does.
    let looked_back = end_replay(app);
    match key.code {
        KeyCode::Esc | KeyCode::Char(' ') if looked_back => {}
        KeyCode::Right | KeyCode::Char('l') => step(app, &across(app), 1),
        KeyCode::Left | KeyCode::Char('h') => step(app, &across(app), -1),
        KeyCode::Down | KeyCode::Char('j') => step(app, &by_left(app), 1),
        KeyCode::Up | KeyCode::Char('k') => step(app, &by_left(app), -1),
        KeyCode::Enter => open(app),
        KeyCode::Char(' ') if total > 0 => {
            app.range.back = Some(0);
            app.range.playing = true;
            app.range.next_step = app.time + 0.6;
        }
        KeyCode::Esc if app.range.pool.is_some() => app.range.pool = None,
        _ => return false,
    }
    true
}

/// Back to now. Says whether the picture was of the past.
fn end_replay(app: &mut App) -> bool {
    app.range.playing = false;
    app.range.back.take().is_some()
}

/// Pools as they stand on the screen, from left to right.
fn across(app: &App) -> Vec<usize> {
    let mut order: Vec<usize> = (0..app.snap.landscape.pools.len()).collect();
    order.sort_by(|a, b| terrain::across(*a).total_cmp(&terrain::across(*b)));
    order
}

/// Pools from the most gain still there to the least.
fn by_left(app: &App) -> Vec<usize> {
    let land = &app.snap.landscape;
    let known = land.known(land.records.len());
    let left = |i: &usize| open_gain(&known[*i]).unwrap_or(-1.0);
    let mut order: Vec<usize> = (0..known.len()).collect();
    order.sort_by(|a, b| left(b).total_cmp(&left(a)));
    order
}

fn step(app: &mut App, order: &[usize], by: isize) {
    let Some(front) = in_front(app) else { return };
    let at = order.iter().position(|i| *i == front).unwrap_or(0);
    let next = order[at.saturating_add_signed(by).min(order.len() - 1)];
    app.range.pool = Some(app.snap.landscape.pools[next].key.clone());
}

/// Gain still to win in a pool that nobody closed.
fn open_gain(k: &Known) -> Option<f64> {
    k.left().filter(|l| *l > 0.0 && k.closed_by.is_none())
}

/// Real gains since the owner left, oldest first, and whether each was a surprise.
fn news(app: &App) -> Vec<(&Record, bool)> {
    let records = app.snap.landscape.records.iter();
    records
        .filter(|r| app.seen.is_some_and(|seen| r.at > seen))
        .filter_map(|r| surprise(app, r).map(|s| (r, s)))
        .collect()
}

/// Did nobody expect this gain? `None` when it is not a gain.
fn surprise(app: &App, r: &Record) -> Option<bool> {
    match &r.fact {
        Fact::Ruled { outcome, leg, .. } if outcome == "accepted" => Some(app.snap.surprised(leg)),
        _ => None,
    }
}

/// The pool the owner chose, or else the one the sentence is about.
fn in_front(app: &App) -> Option<usize> {
    let pools = &app.snap.landscape.pools;
    let chosen = pools
        .iter()
        .position(|p| Some(&p.key) == app.range.pool.as_ref());
    let news = news(app);
    let told = news.iter().rev().find(|n| n.1).or(news.last());
    chosen
        .or(told.map(|n| n.0.pool))
        .or_else(|| by_left(app).first().copied())
}

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    if goal::is_shown(app) {
        return goal::draw(app, buf, area);
    }
    let land = &app.snap.landscape;
    let known = land.known(app.range.back.unwrap_or(land.records.len()));
    let page = page(area);
    let rest = headline(buf, page, &sentence(app, &known));
    // On a narrow screen the name of the hill has a line of its own. Then a line of air.
    let lines = if area.width < 60 { 2 } else { 1 };
    let end = page.height - u16::from(area.height > 12);
    let last = level(page, end - lines, lines);
    let picture = Rect {
        height: last.y.saturating_sub(rest.y),
        y: rest.y,
        ..area
    };
    let front = in_front(app);
    hills(app, buf, picture, &known, front);
    if app.range.back.is_some() {
        time_line(app, buf, last);
    } else if let Some(i) = front {
        about(app, buf, last, i, &known[i]);
    }
    if app.snap.landscape.scale() <= 1e-6 {
        let what = if app.snap.goal.is_some() {
            "A hill rises here for each pool, as high as the gain in it."
        } else {
            "What is done and what is left to do will stand here."
        };
        let words = format!("{what} {}", next_step(app));
        paragraph(buf, rest, 0, 0, words.trim_end(), ink(theme::MUTE));
    } else if let Some(goal) = app.snap.goal.as_ref().filter(|_| area.height > 12) {
        let under = level(page, rest.y - page.y - 1, 1);
        line(buf, under, 0, &goal.statement, ink(theme::FAINT));
    }
}

fn sentence(app: &App, known: &[Known]) -> String {
    let land = &app.snap.landscape;
    if let Some(n) = app.range.back {
        let at = n.checked_sub(1).and_then(|i| land.records.get(i));
        let day = at.and_then(|r| Local.timestamp_opt(r.at as i64, 0).single());
        return day.map_or("Before the first record".to_string(), |d| {
            d.format("%-d %B, %H:%M").to_string()
        });
    }
    let news = news(app);
    if !news.is_empty() {
        let tail = match (news.iter().filter(|n| n.1).count(), news.len()) {
            (0, _) => String::new(),
            (1, 1) => ", a surprise".to_string(),
            (1, _) => ", one of them a surprise".to_string(),
            (n, _) => format!(", {n} of them surprises"),
        };
        return format!("{} since you left{tail}.", count(news.len(), "real gain"));
    }
    if land.scale() <= 1e-6 {
        let tried = known.iter().any(|k| k.verdicts > 0);
        let words = match tried {
            _ if app.snap.goal.is_none() => "There is no goal yet.",
            true => "No real gain so far.",
            false => "No pool has been measured yet.",
        };
        return words.to_string();
    }
    let have = |n: usize| if n == 1 { "has" } else { "have" };
    let won = known.iter().filter(|k| k.won.is_some()).count();
    let more = known.iter().filter(|k| open_gain(k).is_some()).count();
    let pools = count(known.len(), "pool");
    if won == 0 {
        return format!(
            "No gain yet, {more} of {pools} {} more to give.",
            have(more)
        );
    }
    let (a, b) = (have(won), have(more));
    format!("{won} of {pools} {a} a gain, {more} {b} more to give.")
}

/// What an owner with nothing to look at can do.
fn next_step(app: &App) -> String {
    match (&app.snap.goal, held_up(app)) {
        (None, _) => format!("To set a goal: {NEW_GOAL}"),
        (_, Some(why)) => format!("{why}: see System."),
        _ => String::new(),
    }
}

/// The hill in front, in words.
fn about(app: &App, buf: &mut Buffer, area: Rect, i: usize, k: &Known) {
    let pool = &app.snap.landscape.pools[i];
    let name = cut(&plain(&pool.key), LONGEST);
    let won = k.won.as_ref().map(|_| signed(k.gain()));
    let mut tail = match (&won, k.left()) {
        (Some(_), Some(left)) if left > 0.0 => format!(", about {} left", signed(left)),
        (Some(_), Some(_)) => ", all there was".to_string(),
        (Some(_), None) => ", what is left is not known".to_string(),
        (None, Some(left)) => format!(", at most {} there", signed(left)),
        (None, None) if k.verdicts > 0 => ", its size was never measured".to_string(),
        (None, None) => ", never measured".to_string(),
    };
    if let Some(why) = &k.closed_by {
        tail = format!(". Closed: {why}");
    } else if k.left().is_some() && !k.price_measured {
        tail += ", by a guess";
    } else if k.price_stale && k.left().is_some() {
        tail += ", measured on an older version";
    }
    let says = if won.is_some() {
        " won"
    } else {
        "nothing won yet"
    };
    let mut words = vec![
        (won.as_deref().unwrap_or(""), ink(theme::GAIN)),
        (says, ink(theme::MUTE)),
        (&tail, ink(theme::MUTE)),
    ];
    if pool.withheld {
        words = vec![(SEALED, ink(theme::MUTE))];
    }
    let used = line(buf, area, 0, &name, bold(theme::INK));
    if area.height > 1 {
        spans(buf, area, 1, &words);
    } else {
        spans(buf, column(area, used + 3, area.width), 0, &words);
    }
}

/// Where in the past the picture stands.
fn time_line(app: &App, buf: &mut Buffer, area: Rect) {
    let records = &app.snap.landscape.records;
    let (Some(first), Some(n)) = (records.first(), app.range.back) else {
        return;
    };
    let at = records[n.saturating_sub(1)].at;
    let share = ((at - first.at) / (app.now() - first.at).max(1.0)).clamp(0.0, 1.0);
    hairline(buf, area);
    let x = area.x + (f64::from(area.width - 1) * share) as u16;
    buf[(x, area.y)].set_symbol("●").set_fg(theme::INK);
}

fn hills(app: &mut App, buf: &mut Buffer, area: Rect, known: &[Known], front: Option<usize>) {
    if area.height < 2 {
        return;
    }
    let land = &app.snap.landscape;
    let scale = land.scale();
    let hills: Vec<Hill> = (land.pools.iter().zip(known).enumerate())
        .map(|(i, (pool, k))| {
            let (x, y) = terrain::place(i);
            let (height, won) = app.range.shown.get(i).copied().unwrap_or_default();
            let fog = pool.withheld && k.asked;
            Hill {
                x,
                y,
                height: if fog { scale * 0.22 } else { height },
                won,
                se: if fog { scale } else { k.se() },
                fog,
            }
        })
        .collect();
    let is_surprise = |i: usize| {
        let id = known[i].won.as_ref().map(|w| &w.2);
        let record = land.records.iter().find(|r| Some(&r.id) == id);
        record.and_then(|r| surprise(app, r)) == Some(true)
    };
    let surprises: Vec<usize> = (0..hills.len()).filter(|i| is_surprise(*i)).collect();
    let mut canvas = Canvas::new(area.width, area.height);
    let scene = Scene {
        hills: &hills,
        scale,
        noise: land.noise.unwrap_or(0.0),
        time: app.ambient,
        selected: front.filter(|_| app.range.back.is_none()),
    };
    let tops = terrain::draw(&mut canvas, &scene, &surprises);
    let cells: Vec<(u16, u16)> = tops.iter().map(|s| cell(area, s)).collect();

    canvas.blit(buf, area);
    for (pool, (x, y)) in land.pools.clone().iter().zip(&cells) {
        let peak = Rect::new(x.saturating_sub(5), *y, 11, 4).intersection(area);
        app.hit(peak, Intent::Select(pool.key.clone()));
    }
    let mut taken = Vec::new();
    for i in named(app, front) {
        let text = label(app, i, &known[i], surprises.contains(&i));
        let Some(at) = room(area, &cells, i, &text, &taken) else {
            continue;
        };
        clear(buf, at, theme::BG);
        let name = if front == Some(i) {
            bold(theme::INK)
        } else {
            ink(theme::MUTE)
        };
        let number = if known[i].won.is_some() {
            theme::GAIN
        } else {
            theme::MUTE
        };
        let parts = [(text[0].as_str(), name), (&text[1], ink(theme::SURPRISE))];
        spans(
            buf,
            middle(at, width(&text[0]) + width(&text[1])),
            0,
            &parts,
        );
        line(buf, middle(at, width(&text[2])), 1, &text[2], ink(number));
        app.hit(at, Intent::Select(app.snap.landscape.pools[i].key.clone()));
        taken.push(at);
    }
    moment(app, buf, area, &tops);
}

/// The only hills with a name: the one in front, the newest gain since the owner left, the most
/// left to win. In the past, the one that was just written about.
fn named(app: &App, front: Option<usize>) -> Vec<usize> {
    if let Some(n) = app.range.back {
        let last = n.checked_sub(1).map(|i| &app.snap.landscape.records[i]);
        return last.map(|r| r.pool).into_iter().collect();
    }
    let newest = news(app).last().map(|n| n.0.pool);
    let known = app.snap.landscape.known(app.snap.landscape.records.len());
    let most = by_left(app).first().copied();
    let most = most.filter(|i| open_gain(&known[*i]).is_some());
    let mut named: Vec<usize> = Vec::new();
    for i in [front, newest, most].into_iter().flatten() {
        if !named.contains(&i) {
            named.push(i);
        }
    }
    named
}

/// The name of a hill, the mark of a surprise, and one number.
fn label(app: &App, i: usize, k: &Known, surprise: bool) -> [String; 3] {
    let pool = &app.snap.landscape.pools[i];
    let number = match k.left() {
        _ if pool.withheld => "sealed".to_string(),
        _ if k.won.is_some() => signed(k.gain()),
        _ if k.closed_by.is_some() => "closed".to_string(),
        Some(left) if k.price_measured => format!("at most {}", signed(left)),
        Some(left) => format!("a guess: {}", signed(left)),
        None => String::new(),
    };
    let mark = if surprise { " ✦" } else { "" };
    [cut(&plain(&pool.key), LONGEST), mark.to_string(), number]
}

fn cell(area: Rect, top: &Summit) -> (u16, u16) {
    let x = (top.x / 2.0).clamp(0.0, f64::from(area.width - 1));
    let y = (top.y / 4.0).clamp(0.0, f64::from(area.height - 1));
    (area.x + x as u16, area.y + y as u16)
}

fn middle(area: Rect, w: usize) -> Rect {
    column(area, area.width.saturating_sub(w as u16) / 2, w as u16)
}

/// Where a label can stand without covering a summit or another label: right above its hill, or
/// else beside it.
fn room(
    area: Rect,
    tops: &[(u16, u16)],
    i: usize,
    text: &[String; 3],
    taken: &[Rect],
) -> Option<Rect> {
    let w = (width(&text[0]) + width(&text[1])).max(width(&text[2])) as u16;
    let h = 1 + u16::from(!text[2].is_empty());
    let (x, y) = tops[i];
    let least = area.x + 1;
    let centred = x.saturating_sub(w / 2);
    let centred = centred.clamp(least, (area.right().saturating_sub(w + 1)).max(least));
    let spots = [
        (centred, y.checked_sub(h + 1)),
        (centred, y.checked_sub(h)),
        (x + 4, Some(y)),
        (x.saturating_sub(w + 3), Some(y)),
        (centred, y.checked_sub(h + 2)),
        (centred, y.checked_sub(h + 3)),
    ];
    let spots = spots
        .iter()
        .filter_map(|(x, y)| Some(Rect::new(*x, (*y)?, w, h)));
    let free = |at: &Rect| {
        let wide = Rect::new(at.x.saturating_sub(2), at.y, w + 4, h);
        let top = |t: &(u16, u16)| Rect::new(t.0.saturating_sub(1), t.1, 3, 1);
        area.union(*at) == area
            && at.y > area.y
            && !taken.iter().any(|t| t.intersects(wide))
            && !tops.iter().any(|t| top(t).intersects(*at))
    };
    let mut spots = spots.filter(free);
    spots.next()
}

/// A gain that just came in: rings open from its hill.
fn moment(app: &App, buf: &mut Buffer, area: Rect, tops: &[Summit]) {
    let Some(m) = app.moment.as_ref().filter(|_| app.motion) else {
        return;
    };
    let Some(top) = tops.get(m.pool) else { return };
    let at = (
        f64::from(area.x) + top.x / 2.0,
        f64::from(area.y) + top.y / 4.0,
    );
    let color = if m.surprise {
        theme::SURPRISE
    } else {
        heat(m.gain / app.snap.landscape.scale())
    };
    for k in 0..3 {
        let t = (app.time - m.since - f64::from(k) * 0.55) / 1.8;
        fx::ping(buf, area, at, t, color);
    }
}
