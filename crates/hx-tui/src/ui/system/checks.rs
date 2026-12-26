//! What `hx doctor` and the owner confirmed about the tools, and what is still open.

use super::{Does, Page, Row};
use crate::app::App;
use crate::data::DoctorRow;
use crate::theme;

fn is_confirmed(d: &DoctorRow) -> bool {
    d.answers.iter().all(|(_, a)| a == "yes")
}

fn is_failed(d: &DoctorRow) -> bool {
    d.answers.iter().any(|(_, a)| a == "no")
}

/// What is not confirmed, the most pressing first.
pub fn open(app: &App) -> Vec<&DoctorRow> {
    let rows = app.snap.doctor.iter();
    let mut open: Vec<_> = rows.filter(|d| !is_confirmed(d)).collect();
    open.sort_by_key(|d| (!is_failed(d), !d.blocking));
    open
}

pub fn find<'a>(app: &'a App, id: &str) -> Option<&'a DoctorRow> {
    app.snap.doctor.iter().find(|d| d.id == id)
}

/// Colour and word of a check that is out of order.
fn mark(d: &DoctorRow) -> (Option<ratatui::style::Color>, &'static str) {
    match (is_confirmed(d), is_failed(d), d.blocking) {
        (false, true, _) => (Some(theme::STOP), "failed"),
        (false, _, true) => (Some(theme::SIGNAL), "needed first"),
        _ => (None, ""),
    }
}

pub fn front(app: &App) -> Row {
    let open = open(app);
    let total = app.snap.doctor.len();
    let words = format!("{} of {total} confirmed", total - open.len());
    let tone = open.first().and_then(|d| mark(d).0);
    Row::new("#checks", "Checks", words, Does::Open(Page::Checks)).tone(tone)
}

pub fn sentence(app: &App) -> String {
    let open = open(app);
    let total = app.snap.doctor.len();
    let then = match open.iter().filter(|d| d.blocking).count() {
        0 => "The swarm can run without them.",
        _ => "Do not leave the swarm alone before those needed first are.",
    };
    match open.len() {
        0 => format!("All {total} checks are confirmed."),
        n if n == total => "Nothing is confirmed yet. hx doctor runs the checks.".to_string(),
        n => format!("{n} of {total} checks are not confirmed. {then}"),
    }
}

pub fn rows(app: &App) -> Vec<Row> {
    let mut rows: Vec<Row> = open(app).into_iter().map(one).collect();
    let rest = app.snap.doctor.len() - rows.len();
    if rest > 0 {
        let does = Does::Open(Page::Confirmed);
        rows.push(Row::new("#confirmed", "Confirmed", rest.to_string(), does));
    }
    rows
}

pub fn confirmed(app: &App) -> Vec<Row> {
    let rows = app.snap.doctor.iter();
    rows.filter(|d| is_confirmed(d)).map(one).collect()
}

fn one(d: &DoctorRow) -> Row {
    let (tone, word) = mark(d);
    Row::new(&d.id, title(d), word, Does::Open(Page::Check(d.id.clone()))).tone(tone)
}

/// How one check stands, tool by tool.
pub fn answer(d: &DoctorRow) -> String {
    let with = |test: fn(&str) -> bool| {
        let tools = d.answers.iter().filter(|(_, a)| test(a)).map(|(t, _)| *t);
        tools.collect::<Vec<_>>().join(", ")
    };
    let failed = with(|a| a == "no");
    let open = with(|a| a != "no" && a != "yes");
    let mut parts = Vec::new();
    if !failed.is_empty() {
        parts.push(format!("failed for {failed}"));
    }
    if !open.is_empty() {
        parts.push(format!("not confirmed for {open}"));
    }
    if parts.is_empty() {
        parts.push("confirmed".to_string());
    }
    format!("{}: {}.", title(d), parts.join(", "))
}

pub fn help(d: &DoctorRow) -> String {
    if is_confirmed(d) {
        return String::new();
    }
    let first = d.answers.iter().find(|(_, a)| a != "yes");
    let mut lines = Vec::new();
    if d.by_owner {
        let subjects: &[&str] = match d.id.as_str() {
            "D-01" => &["plan_tier <plan>"],
            "D-02" => &["overflow off", "training_switch off", "api_credits <value>"],
            "D-24" => &["action_terms <value>"],
            _ => &["<subject> <value>"],
        };
        lines.push("Only you can confirm this. Look, then record it:".to_string());
        for subject in subjects {
            lines.push(format!("hx attest {} {subject}", first.map_or("", |f| f.0)));
        }
    } else {
        lines.push(format!("To check again:\nhx doctor --item {}", d.id));
        lines.push("It makes a few very small calls on your plans.".to_string());
    }
    if d.blocking {
        lines.push("Do not leave the swarm alone before this is settled.".to_string());
    }
    lines.join("\n")
}

/// What a check is about, in the owner's words. A check this list does not know keeps its own.
fn title(d: &DoctorRow) -> &str {
    match d.id.as_str() {
        "D-01" => "The plan of each vendor is known",
        "D-02" => "Training and paid overflow are off",
        "D-03" => "Sign-in works for the worker user",
        "D-04" => "The sandbox lets files out and nothing else",
        "D-05" => "A leg builds and tests without being asked",
        "D-06" => "What is left of the plan can be read",
        "D-07" => "A run that hits the limit says when it resets",
        "D-08" => "A plan limit is recognised",
        "D-09" => "Several sessions stay apart in one server",
        "D-10" => "The usage report has the expected shape",
        "D-11" => "Two sessions at once stay apart",
        "D-12" => "The number of helpers can be capped",
        "D-13" => "Web search can be switched off",
        "D-14" => "How many sessions each vendor really allows",
        "D-15" => "Results come back in the agreed form",
        "D-16" => "Every window tells its use and its reset",
        "D-17" => "A denied tool call is noticed",
        "D-18" => "No API key reaches a leg",
        "D-19" => "Nothing is remembered between sessions",
        "D-20" => "A grader answers and writes nothing else",
        "D-21" => "The exact model version is known",
        "D-22" => "Sign-in works for a second worker user",
        "D-23" => "A grader ignores orders hidden in an entry",
        "D-24" => "The terms of each platform were read",
        "D-25" => "A closed session can be resumed to talk",
        _ => &d.summary,
    }
}
