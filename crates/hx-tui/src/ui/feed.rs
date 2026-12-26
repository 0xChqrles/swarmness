//! The feed: what happened since the owner last looked. One line per result, newest first.

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Local};
use crossterm::event::{KeyCode, KeyEvent};
use hx_core::FeedItem;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

use crate::app::{App, Intent, Purpose};
use crate::data::is_citation_id;
use crate::kit::{
    bold, clear, column, editor, ink, level, line, right, row, short_outcome, Cursor,
};
use crate::landscape::epoch;
use crate::text::{ago, count, number as quantity, plain, signed, width, worth};
use crate::theme;
use crate::ui::{headline, list, page, travel, Entry, Hint, Item};

/// One record of the ledger, read once each time the ledger changes.
struct Record {
    at: f64,
    /// What a build earned, or a new version. The rest shows with "everything".
    is_result: bool,
    is_gain: bool,
    item: Item,
    /// All it can be found by, in lower case.
    words: String,
}

#[derive(Default)]
pub struct State {
    everything: bool,
    cursor: Cursor,
    /// The owner moved off the first row: it stays put whatever comes in above it.
    held: bool,
    /// What the list was made from: when it was read, how much, everything or not, the search.
    made: Option<(f64, usize, bool, String)>,
    records: Vec<Record>,
    entries: Vec<Entry>,
    ids: Vec<String>,
    page: isize,
}

// ------------------------------------------------------------------ reading

fn text_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// Every text inside `v`, one after the other.
fn gather(v: &Value, out: &mut String) {
    match v {
        Value::String(s) => {
            out.push(' ');
            out.push_str(s);
        }
        Value::Array(list) => list.iter().for_each(|v| gather(v, out)),
        Value::Object(map) => map.values().for_each(|v| gather(v, out)),
        _ => {}
    }
}

/// What waits for an answer is in Decide, and a leg speaks through the verdict it earned.
fn read_all(feed: &[FeedItem]) -> Vec<Record> {
    let reports: BTreeMap<&str, &FeedItem> = feed
        .iter()
        .filter(|i| i.kind == "leg_outcome")
        .map(|i| (i.record_id.as_str(), i))
        .collect();
    let mut silent = reports.clone();
    for i in feed.iter().filter(|i| i.kind == "verdict") {
        silent.remove(text_of(&i.details, "leg").unwrap_or_default());
    }
    feed.iter()
        .filter(|i| match i.kind.as_str() {
            "proposal_waiting" => false,
            "leg_outcome" => silent.contains_key(i.record_id.as_str()),
            _ => true,
        })
        .map(|i| {
            let leg = match i.kind.as_str() {
                "verdict" => text_of(&i.details, "leg").unwrap_or_default(),
                _ => &i.record_id,
            };
            read(i, reports.get(leg).copied())
        })
        .collect()
}

fn read(from: &FeedItem, report: Option<&FeedItem>) -> Record {
    let d = &from.details;
    let said = |key: &str| text_of(d, key);
    let number = |key: &str| d[key].as_f64().map_or("unknown".to_string(), signed);
    let mut item = Item {
        id: from.record_id.clone(),
        title: from.summary.clone(),
        ..Item::default()
    };
    let (mut is_result, mut is_gain) = (false, false);
    match from.kind.as_str() {
        "verdict" => {
            item.title = said("asked").unwrap_or("A build").to_string();
            // Only a candidate can win or lose: a ceiling is a build made wrong on purpose.
            let used_as = said("use").unwrap_or("candidate");
            is_result = used_as == "candidate";
            item.value = match (used_as, said("outcome").unwrap_or_default()) {
                ("ceiling", _) => format!("at most {}", number("mean")),
                ("candidate", "accepted") => {
                    is_gain = true;
                    item.tone = Some(theme::GAIN);
                    let mean = d["mean"].as_f64();
                    let origin = said("origin").unwrap_or_default();
                    mean.map_or("unknown".to_string(), |m| worth(origin, m, said("unit")))
                }
                ("candidate", "worse") => "a loss".to_string(),
                ("candidate", "rider") => "not measurable".to_string(),
                ("candidate", other) => short_outcome(other),
                _ => "a check".to_string(),
            };
        }
        "base_promoted" => {
            is_result = true;
            item.title = "The swarm builds on a new version".to_string();
            if said("audit") == Some("fail") {
                item.value = "audit failed".to_string();
            }
        }
        "price" => {
            item.value = format!("at most {}", number("value"));
            item.note = match said("origin") {
                Some("guessed") => "A guess, not measured",
                Some("measured") if d["stale"] == true || d["stale"] == 1 => {
                    "Measured on an older version"
                }
                Some("measured") => "",
                _ => "Not measured",
            }
            .to_string();
        }
        "closure" if said("reopened_by").is_some() => item.value = "open again".to_string(),
        "closure" => item.value = "closed".to_string(),
        "card" => item.value = "a note".to_string(),
        "issue" => item.value = "an objection".to_string(),
        "leg_outcome" if said("answer") == Some("blocked") => item.value = "blocked".to_string(),
        "leg_outcome" if d["designs"] == true => item.value = "wrote a plan".to_string(),
        "leg_outcome" => item.value = "not judged".to_string(),
        _ => {
            if let (Some(metric), Some(v)) = (said("metric"), d["value"].as_f64()) {
                item.title = format!("{} {}", quantity(v), plain(metric));
            }
            item.value = "a reading".to_string();
        }
    }
    let mut words = format!("{} {} {} {}", item.id, item.title, item.note, item.value);
    if is_gain {
        words.push_str(" a real gain");
    }
    gather(d, &mut words);
    if let Some(report) = report {
        words.push_str(&format!(" {} {}", report.record_id, report.summary));
        gather(&report.details, &mut words);
        if report.details["surprises"]
            .as_array()
            .is_some_and(|s| !s.is_empty())
        {
            words.push_str(" surprise");
            item.title.insert_str(0, "✦ ");
        }
    }
    Record {
        at: epoch(&from.ts).unwrap_or(0.0),
        is_result,
        is_gain,
        item,
        words: plain(&words).to_lowercase(),
    }
}

/// What is searched for: the text being typed, or the one that was kept.
fn query(app: &App) -> String {
    let typed = match &app.composer {
        Some((Purpose::Find, composer)) => Some(composer),
        _ => app.draft(&Purpose::Find),
    };
    typed.map_or(String::new(), |c| plain(c.text().trim()).to_lowercase())
}

/// Holds every word of the search. An id is matched whole: `v2` does not find `v20`.
fn holds(record: &Record, query: &str) -> bool {
    query.split_whitespace().all(|word| {
        if is_citation_id(word) {
            let mut all = record.words.split(|c: char| !c.is_alphanumeric());
            all.any(|w| w == word)
        } else {
            record.words.contains(word)
        }
    })
}

fn day(at: f64) -> String {
    let when = DateTime::from_timestamp(at as i64, 0).unwrap_or_default();
    let (when, today) = (when.with_timezone(&Local), Local::now());
    match today.num_days_from_ce() - when.num_days_from_ce() {
        0 => "Today".to_string(),
        1 => "Yesterday".to_string(),
        _ if when.year() == today.year() => when.format("%a %-d %b").to_string(),
        _ => when.format("%a %-d %b %Y").to_string(),
    }
}

/// Brings the list up to date with the ledger, the choice of `f` and the search.
fn sync(app: &mut App) {
    let query = query(app);
    let (read_at, size) = (app.snap.read_at, app.snap.feed.len());
    let s = &mut app.feed;
    let now = (read_at, size, s.everything, query.clone());
    if s.made.as_ref() == Some(&now) {
        return;
    }
    if s.made
        .as_ref()
        .is_none_or(|m| (m.0, m.1) != (read_at, size))
    {
        s.records = read_all(&app.snap.feed);
    }
    let chosen = s.cursor.id().unwrap_or_default().to_string();
    let offset = place(&s.entries, &chosen).saturating_sub(s.cursor.top);

    (s.entries, s.ids) = (Vec::new(), Vec::new());
    let mut last_day = String::new();
    let mut left = app.seen;
    // A search looks through everything.
    let shows = |r: &&Record| {
        if query.is_empty() {
            r.is_result || s.everything
        } else {
            holds(r, &query)
        }
    };
    for record in s.records.iter().filter(shows) {
        if left.is_some_and(|t| record.at <= t) {
            left = None;
            if !s.ids.is_empty() {
                s.entries.push(Entry::Heading("You were here".to_string()));
            }
        }
        let day = day(record.at);
        if day != last_day {
            s.entries.push(Entry::Heading(day.clone()));
            last_day = day;
        }
        s.entries.push(Entry::Item(record.item.clone()));
        s.ids.push(record.item.id.clone());
    }

    if s.ids.contains(&query) && s.made.as_ref().is_some_and(|m| m.3 != query) {
        // Looking for a record by its id goes to it, past what only names it.
        s.cursor.select(query);
        s.held = true;
    } else if s.held && s.ids.contains(&chosen) {
        // News above does not move the row being read.
        s.cursor.top = place(&s.entries, &chosen).saturating_sub(offset);
    } else {
        s.cursor = Cursor::default();
        s.held = false;
    }
    s.cursor.follow(&s.ids);
    s.made = Some(now);
}

/// The line that `id` stands on in the list, or how long the list is when it is not there.
fn place(entries: &[Entry], id: &str) -> usize {
    let mut y = 0;
    for (n, entry) in entries.iter().enumerate() {
        y += match entry {
            Entry::Heading(_) => 1 + usize::from(n > 0),
            Entry::Item(i) if i.id == id => return y,
            Entry::Item(i) => 1 + usize::from(!i.note.is_empty()),
        };
    }
    y
}

// -------------------------------------------------------------------- keys

pub fn hints(app: &App) -> Vec<Hint> {
    let s = &app.feed;
    let mut hints = Vec::new();
    if !s.ids.is_empty() {
        hints.push(("⏎", "open"));
    }
    if !query(app).is_empty() {
        hints.push(("esc", "clear the search"));
    } else if !s.records.is_empty() {
        hints.push(("/", "search"));
        hints.push((
            "f",
            if s.everything {
                "results only"
            } else {
                "everything"
            },
        ));
    }
    hints
}

pub fn focused(app: &App) -> Option<String> {
    app.feed.cursor.id().map(str::to_string)
}

/// A click chooses a row, a click on the chosen one opens it.
pub fn select(app: &mut App, id: &str) {
    if app.feed.cursor.id() == Some(id) {
        app.open(id);
    } else {
        app.feed.cursor.select(id);
        app.feed.held = true;
    }
}

fn forget_search(app: &mut App) {
    // Taking the draft into the editor and closing it without keeping it.
    app.compose(Purpose::Find);
    app.composer = None;
}

fn walk(app: &mut App, by: isize) {
    let s = &mut app.feed;
    s.cursor.step(&s.ids, by);
    // On the first row the list follows what comes in.
    s.held = s.cursor.index() > 0;
}

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    sync(app);
    let page = app.feed.page.max(1);
    if let Some(by) = travel(key.code, page) {
        walk(app, by);
        return true;
    }
    match key.code {
        KeyCode::Enter => {
            if let Some(id) = focused(app) {
                app.open(&id);
            }
        }
        KeyCode::Char('/') => app.compose(Purpose::Find),
        KeyCode::Char('f') => {
            forget_search(app);
            app.feed.everything = !app.feed.everything;
        }
        KeyCode::Esc if !query(app).is_empty() => forget_search(app),
        KeyCode::Esc if app.feed.everything => app.feed.everything = false,
        _ => return false,
    }
    true
}

// ----------------------------------------------------------------- drawing

fn sentence(app: &App) -> String {
    let records = &app.feed.records;
    let results = || records.iter().filter(|r| r.is_result);
    if results().next().is_none() {
        return "No result yet.".to_string();
    }
    let since = app.seen.unwrap_or(0.0);
    let gains = results().filter(|r| r.is_gain && r.at > since).count();
    let what = if gains > 0 {
        count(gains, "real gain")
    } else if results().any(|r| r.at > since) {
        "No real gain".to_string()
    } else if records.iter().any(|r| r.at > since) {
        "No new result".to_string()
    } else {
        "Nothing new".to_string()
    };
    match app.seen.map(|t| app.now() - t) {
        None => format!("{what} so far."),
        Some(gone) if gone < 60.0 => format!("{what} since you left."),
        Some(gone) => format!("{what} since you left, {}.", ago(gone)),
    }
}

/// Right of the sentence: what is searched for, or that everything is shown. Nothing when the
/// list is the usual one. Returns the cells used.
fn aside(app: &App, buf: &mut Buffer, area: Rect) -> u16 {
    let most = (area.width * 2 / 5).min(30);
    let at = column(row(area, 0), area.width - most, most);
    if let Some((Purpose::Find, text)) = &app.composer {
        line(buf, at, 0, "/", bold(theme::INK));
        editor(buf, column(at, 2, most), text, app.blink(), "a word");
        return most;
    }
    let query = query(app);
    let text = match (query.is_empty(), app.feed.everything) {
        (false, _) => format!("/ {query}"),
        (true, true) => "everything".to_string(),
        (true, false) => return 0,
    };
    right(buf, at, 0, &text, ink(theme::FAINT))
}

pub fn draw(app: &mut App, buf: &mut Buffer, area: Rect) {
    sync(app);
    let area = page(area);
    let used = aside(app, buf, area);
    let left = column(area, 0, area.width - used - if used > 0 { 2 } else { 0 });
    let under = headline(buf, left, &sentence(app)).y - area.y;
    let room = level(area, under, area.height);
    let sealed = app.snap.sealed;
    let rows = level(room, 0, room.height - if sealed > 0 { 2 } else { 0 });

    let mut s = std::mem::take(&mut app.feed);
    list(app, buf, rows, &s.entries, &mut s.cursor);
    let above = s.entries.iter().take(s.cursor.top);
    let above = above.filter(|e| matches!(e, Entry::Item(_))).count();
    if s.held && above > 0 {
        let words = format!("↑ {above} newer above");
        clear(buf, row(rows, 0), theme::BG);
        line(buf, rows, 0, &words, ink(theme::MUTE));
        app.hit(row(rows, 0), Intent::Press(KeyCode::Home));
    }
    s.page = rows.height as isize - 2;
    let end = place(&s.entries, "").min(rows.height as usize) as u16;
    app.feed = s;

    if end == 0 && !query(app).is_empty() {
        line(buf, rows, 0, "Nothing holds these words", ink(theme::FAINT));
    }
    if sealed > 0 {
        let are = if sealed == 1 { "is" } else { "are" };
        let short = format!("{} {are} sealed", count(sealed, "record"));
        let long = format!("{short} until the judge has ruled");
        let fits = width(&long) <= room.width as usize;
        let text = if fits { &long } else { &short };
        line(buf, room, end + 1, text, ink(theme::FAINT));
    }
}
