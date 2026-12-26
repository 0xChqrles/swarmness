//! What a waiting item is called, and what its sheet says.

use hx_bench::owner_decisions::APPROVAL_HOURS;
use hx_core::ProposalRecord;
use ratatui::style::Style;
use serde_json::Value;

use crate::app::App;
use crate::data::{advice, extract_cited_ids, Advice, Alert, Approval, Ask, Plan, Snapshot};
use crate::kit::{bold, ink, outcome};
use crate::landscape::{epoch, Fact};
use crate::text::{capital, count, cut, plain, rule, signed, span, worth, wrap};
use crate::theme;

/// Hours a lease given from here lasts.
pub(super) const LEASE_HOURS: i64 = 12;

/// The name of a waiting item. Every screen that lists one takes it from here.
pub fn title(snap: &Snapshot, ask: &Ask) -> String {
    match ask {
        Ask::Alert(a) => alert(snap, a).title,
        Ask::Approval(Approval::Release(_)) => "Send a release for official scoring".to_string(),
        Ask::Approval(a @ Approval::Action(x)) if a.is_handed() => {
            format!("Yours to do: {}", plain(&x.action_type))
        }
        Ask::Approval(Approval::Action(x)) => capital(&plain(&x.action_type)),
        Ask::Proposal(p) => proposal_title(snap, p),
        Ask::Ratings(n) => format!("Rate {}", count(*n, "blind pair")),
    }
}

/// The name of a proposal, waiting or not.
pub fn proposal_title(snap: &Snapshot, p: &ProposalRecord) -> String {
    match p.action.as_str() {
        "ask" => capital(field(p, "statement").unwrap_or("Ask a new question")),
        "route" => {
            let to = ["preferred_slot", "preferred_family", "preferred_model"];
            let to: Vec<&str> = to.iter().filter_map(|k| field(p, k)).collect();
            let to = if to.is_empty() {
                "the freest plan".to_string()
            } else {
                to.join(", ")
            };
            match field(p, "question_kind").filter(|k| *k != "*") {
                Some(kind) => format!("Send “{kind}” questions to {to}"),
                None => format!("Send every question to {to}"),
            }
        }
        verb => {
            let verb = match verb {
                "pin" => "Put first".to_string(),
                "drop" => "Close".to_string(),
                other => capital(&plain(other)),
            };
            let id = p.question.as_deref().or(field(p, "target_question"));
            format!("{verb}: {}", id.map_or("a question", |q| asked(snap, q)))
        }
    }
}

/// What a question asks, or its id when that is not on the map.
fn asked<'a>(snap: &'a Snapshot, id: &'a str) -> &'a str {
    let found = snap.landscape.records.iter().find(|r| r.id == id);
    match found.map(|r| &r.fact) {
        Some(Fact::Asked { statement, .. }) => statement,
        _ => id,
    }
}

fn field<'a>(p: &'a ProposalRecord, key: &str) -> Option<&'a str> {
    let text = p.payload.get(key).and_then(Value::as_str);
    text.filter(|s| !s.trim().is_empty())
}

/// The harness only prepares it: the owner carries it out.
fn by_hand(a: &Approval) -> bool {
    matches!(a, Approval::Action(x) if x.mode.as_str() == "manual")
}

/// The service refuses to approve a release that has no export report.
pub(super) fn can_approve(a: &Approval) -> bool {
    match a {
        Approval::Action(_) => true,
        Approval::Release(r) => {
            let report = r.export_report_hash.as_deref();
            report.is_some_and(|h| !h.trim().is_empty())
        }
    }
}

/// The one command to type, for what no key of this screen settles.
pub(super) fn command(snap: &Snapshot, ask: &Ask) -> Option<String> {
    match ask {
        Ask::Alert(a) => alert(snap, a).command,
        Ask::Approval(a) if a.is_handed() => {
            Some(format!("hx act done {} --id <outside-id>", a.id()))
        }
        _ => None,
    }
}

// ------------------------------------------------------------------- alerts

struct Told {
    title: String,
    means: String,
    /// What to type, when no key of this screen does it.
    command: Option<String>,
}

fn alert(snap: &Snapshot, a: &Alert) -> Told {
    let told = |title: &str, means: &str, command: &str| Told {
        title: title.to_string(),
        means: means.to_string(),
        command: (!command.is_empty()).then(|| command.to_string()),
    };
    let id = a.record.as_deref().unwrap_or("<id>");
    let question = |state: &str, why: &str| {
        // The question behind a check of the judge has no name here.
        let Some(q) = &a.record else {
            return told(&a.summary, why, "");
        };
        let means = format!("{why} Reopen it here, or close it for good with:");
        let drop = format!("hx drop {q} --reason TEXT");
        told(&format!("{state}: {}", asked(snap, q)), &means, &drop)
    };
    match a.kind.as_str() {
        "no_lease" | "lease_expired" => told(
            "The swarm has no lease",
            "No new leg may start until you give it some hours.",
            "",
        ),
        "lease_ending" => told(
            "The lease ends soon",
            "After that no new leg may start.",
            "",
        ),
        "question_blocked" => question("Stuck", "It failed too often to be tried again."),
        "refused_by_safeguards" => {
            question("Refused by a model", "The vendor's safeguards declined it.")
        }
        "sign_in_lost" => told(
            &format!("{} is signed out", capital(id)),
            "No leg can start with it. Sign in with its own tool as the worker user, then check it:",
            "hx doctor",
        ),
        "quarantined_adapter" => told(
            &format!("{} is set aside", capital(id)),
            "Its tool changed, or refused a call. No leg starts with it until the check passes:",
            "hx doctor",
        ),
        "acceptances_frozen" => told(
            "No gain is accepted for now",
            "Measuring drifts. It has to read zero as zero again before a gain counts.",
            "",
        ),
        "plan_awaits_owner" => {
            let plans: Vec<&Plan> = snap.plans.iter().filter(|p| p.goal == *id).collect();
            let first = plans.first().map_or("<plan>", |p| &p.id);
            let told_by = plans.iter().map(|p| plan(p)).collect::<Vec<_>>();
            told(
                "Is this what done means?",
                &told_by.join("\n\n"),
                &format!("hx judge adopt {first}"),
            )
        }
        "judge_awaits_lock" => told(
            "A judge is ready to be locked",
            "It gives no verdict before you lock it. The command first shows what it cannot see:",
            &format!("hx judge lock {id}"),
        ),
        "open_exploit" => told(
            "Someone found a way to fool the judge",
            "It scores without a real gain. Uphold it, or type --dismiss instead:",
            &format!("hx judge rule {id} --uphold"),
        ),
        "judge_issue" => told(
            "The judge is questioned",
            "Upholding stops acceptances until it is repaired. Or type --dismiss instead:",
            &format!("hx judge rule {id} --uphold"),
        ),
        "ratings_needed" => told(
            "The judge needs your ratings",
            "It is paused until you have rated some pairs, and none is ready on this screen.",
            "hx rate",
        ),
        "horizon_reached" => told(
            "The goal has reached its date",
            "Change its charter to go on, or close it:",
            &format!("hx goal close {id}"),
        ),
        "undelivered_alert" => told(
            "An alert did not reach you",
            "The push channel failed, so others may fail too. Check how it is set up.",
            "",
        ),
        "action_manual_pending" => told(
            "Something is yours to do",
            "You approved it and carry it out yourself. Then say so:",
            &format!("hx act done {id} --id <outside-id>"),
        ),
        "action_unknown" => told(
            "Something was sent, or was not",
            "No readable answer came back. Look on the platform first: it must not go out twice.",
            "hx act list",
        ),
        _ => told(&capital(&a.summary), &capital(&a.action), ""),
    }
}

// -------------------------------------------------------------------- sheet

/// One line of a sheet. A line that rests on a record opens it.
/// What a plan says, for an owner who has to choose one. The words of the agent come first here:
/// there is nothing else to know about it yet.
fn plan(p: &Plan) -> String {
    let by = p
        .family
        .as_deref()
        .map_or(String::new(), |f| format!(", by {f}"));
    let mut out = format!("Plan {}{by}. {}", p.id, p.summary.trim());
    if let Some(d) = &p.done {
        out += &format!("\nDone when {}.", rule(&d.metric, &d.op, d.value));
    }
    if !p.blind.is_empty() {
        out += &format!("\nIt cannot see: {}", p.blind.join(" "));
    }
    out
}

#[derive(Default)]
pub(super) struct Line {
    pub(super) number: String,
    pub(super) number_style: Style,
    pub(super) text: String,
    pub(super) style: Style,
    pub(super) link: Option<String>,
    /// Has to be on screen before the owner may say yes.
    pub(super) vital: bool,
}

struct Sheet {
    width: usize,
    lines: Vec<Line>,
}

impl Sheet {
    fn add(&mut self, text: &str, style: Style) {
        for text in wrap(text, self.width) {
            self.lines.push(Line {
                text,
                style,
                ..Line::default()
            });
        }
    }

    /// The same, with air above it.
    fn say(&mut self, text: &str, style: Style) {
        self.lines.push(Line::default());
        self.add(text, style);
    }
}

/// Lines a title may take. The whole of a longer one stands lower.
const TITLE: usize = 3;
/// Files of a release named on its sheet.
const FILES: usize = 6;

/// Everything there is to read before an answer, wrapped to `width`.
pub(super) fn sheet(app: &App, ask: &Ask, width: u16) -> Vec<Line> {
    let mut s = Sheet {
        width: width as usize,
        lines: Vec::new(),
    };
    // A long statement must not push away what the program says about it.
    let title = title(&app.snap, ask);
    let mut top = wrap(&title, s.width);
    if top.len() > TITLE {
        let last = top.split_off(TITLE - 1).join(" ");
        top.push(cut(&last, s.width));
    }
    for line in top {
        s.add(&line, bold(theme::INK));
    }
    match ask {
        Ask::Alert(a) => {
            s.say(&alert(&app.snap, a).means, ink(theme::INK));
        }
        Ask::Approval(a) => approval(app, a, &mut s),
        Ask::Proposal(p) => proposal(app, p, &mut s),
        Ask::Ratings(_) => {
            let words =
                "You see two texts and say which is better. It takes a minute or two each, \
                         and an answer cannot be taken back.";
            s.say(words, ink(theme::INK));
        }
    }
    if let Some(command) = command(&app.snap, ask) {
        s.say(&command, bold(theme::INK));
    }
    s.lines
}

/// Free text of a proposal, in reading order. The statement is the title of a new question.
const PROSE: [&str; 5] = ["statement", "hypothesis", "rationale", "reason", "note"];
/// What every proposal carries. Anything else is shown as it is.
const USUAL: [&str; 16] = [
    "kind",
    "pool",
    "price",
    "sources",
    "closure",
    "base",
    "goal",
    "class",
    "card_allowance",
    "target_question",
    "question_kind",
    "tag",
    "preferred_slot",
    "preferred_family",
    "preferred_model",
    "fallback",
];

fn proposal(app: &App, p: &ProposalRecord, s: &mut Sheet) {
    let allowance = p.payload.get("card_allowance").and_then(Value::as_u64);
    let effect = match p.action.as_str() {
        "ask" => {
            let cost = match allowance {
                Some(n) => format!("It may use up to {}.", count(n as usize, "measurement")),
                None => "How many measurements it may use is not recorded.".to_string(),
            };
            format!("If you accept, it joins the queue and a leg may take it up. {cost}")
        }
        "pin" => "If you accept, it goes to the front of the queue. Nothing else changes.".into(),
        "drop" => "If you accept, no leg takes it up any more.".to_string(),
        "reopen" => "If you accept, a leg may take it up again.".to_string(),
        "route" => {
            let only = field(p, "tag").map_or(String::new(), |t| format!(", if tagged “{t}”"));
            let busy = match field(p, "fallback") {
                Some("wait") => "they wait for it",
                _ => "they go to the freest plan",
            };
            format!("If you accept, they go there first{only}. When it is busy, {busy}.")
        }
        other => format!("If you accept, the harness carries out “{}”.", plain(other)),
    };
    s.say(&effect, ink(theme::INK));
    for (key, value) in p.payload.as_object().into_iter().flatten() {
        let known = USUAL.contains(&key.as_str()) || PROSE.contains(&key.as_str());
        let private = value.as_str().is_none_or(|v| v == "private");
        if value.is_null() || known && (key != "class" || private) {
            continue;
        }
        let value = value.as_str().map_or(value.to_string(), str::to_string);
        s.say(
            &capital(&format!("{}: {value}", plain(key))),
            ink(theme::MUTE),
        );
    }

    let ids = sources(p);
    let known: Vec<Line> = ids.iter().filter_map(|id| evidence(app, id)).collect();
    let more = ids.len() - known.len().min(3);
    if !ids.is_empty() {
        s.say("It rests on", ink(theme::FAINT));
    }
    for line in known.into_iter().take(3) {
        let indent = if line.number.is_empty() { 0 } else { 7 };
        for (i, text) in wrap(&line.text, s.width - indent).into_iter().enumerate() {
            s.lines.push(Line {
                number: match (indent, i) {
                    (0, _) => String::new(),
                    (_, 0) => format!("{:7}", line.number),
                    _ => " ".repeat(indent),
                },
                text,
                link: line.link.clone(),
                ..line
            });
        }
    }
    if more > 0 {
        s.add(
            &format!("{} not shown here", count(more, "record")),
            ink(theme::MUTE),
        );
    }

    // The words of whoever proposed it come last: what the program knows is never under them.
    let is_whole = |text: &str| wrap(text, s.width).len() <= TITLE;
    let words: Vec<&str> = PROSE
        .iter()
        .filter_map(|key| {
            let text = field(p, key)?;
            let said = *key == "statement" && p.action == "ask" && is_whole(text);
            (!said).then_some(text)
        })
        .collect();
    for why in words {
        s.say(why, ink(theme::MUTE));
    }
}

/// The records a proposal cites, each once.
fn sources(p: &ProposalRecord) -> Vec<String> {
    let cited = p.payload.get("sources").and_then(Value::as_array);
    let cited = cited.into_iter().flatten().filter_map(Value::as_str);
    let named = ["price", "closure"].iter().filter_map(|k| field(p, k));
    let prose = PROSE.iter().filter_map(|k| field(p, k));
    let mut out: Vec<String> = Vec::new();
    for id in cited
        .chain(named)
        .map(str::to_string)
        .chain(prose.flat_map(extract_cited_ids))
    {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// What the ledger knows of a cited record. `None` when it is sealed or not known here: such a
/// record is counted and not named.
fn evidence(app: &App, id: &str) -> Option<Line> {
    let land = &app.snap.landscape;
    let mut line = Line {
        style: ink(theme::MUTE),
        number_style: ink(theme::MUTE),
        link: Some(id.to_string()),
        ..Line::default()
    };
    if let Some(r) = land.records.iter().find(|r| r.id == id) {
        let place = plain(&land.pools[r.pool].key);
        line.text = match &r.fact {
            Fact::Ruled {
                outcome: name,
                mean,
                origin,
                unit,
                ..
            } => {
                line.number = worth(origin, *mean, unit.as_deref());
                if name == "accepted" {
                    line.number_style = ink(theme::GAIN);
                }
                format!("{} on {place}", outcome(name))
            }
            Fact::Priced {
                value,
                measured,
                stale,
                ..
            } => {
                line.number = signed(*value);
                let how = match (measured, stale) {
                    (false, _) => ", an estimate nobody measured",
                    (true, true) => ", measured on an older version",
                    (true, false) => "",
                };
                format!("at most, on {place}{how}")
            }
            Fact::Asked { statement, .. } => statement.clone(),
            Fact::Closed { killed_by } => format!("Given up on {place}: {killed_by}"),
        };
        return Some(line);
    }
    let leg = app.snap.leg(id).filter(|l| !l.sealed)?;
    line.text = format!("A leg on: {}", leg.statement);
    Some(line)
}

fn approval(app: &App, a: &Approval, s: &mut Sheet) {
    let body = ink(theme::INK);
    if !can_approve(a) {
        let why = "It has no export report, so it cannot be approved.";
        s.say(why, ink(theme::STOP));
    }
    if !a.is_approved() {
        let yes = match a {
            _ if by_hand(a) => format!(
                "If you approve, you have {APPROVAL_HOURS} h to carry it out yourself. The \
                 harness sends nothing."
            ),
            _ => {
                let to = match a {
                    Approval::Action(_) => "be sent",
                    Approval::Release(_) => "go to the official evaluator",
                };
                format!(
                    "If you approve, it may {to} in the next {APPROVAL_HOURS} h. Once sent, it \
                     cannot be taken back."
                )
            }
        };
        s.say(&yes, body);
        match a {
            Approval::Action(_) => {
                let hidden =
                    "The ledger holds a hash of it, not its content. Read it where it was \
                              prepared before you answer.";
                s.say(hidden, body);
            }
            Approval::Release(r) => files(app, &r.id, s),
        }
    }
    if let Approval::Release(r) = a {
        let words = match r.chance.map(|c| (c, advice(c))) {
            None => "Its chance to pass was never computed.".to_string(),
            Some((c, (Advice::Open, _))) => format!("Its chance to pass is {:.0} %.", c * 100.0),
            Some((c, (_, why))) => format!("Its chance to pass is {:.0} %. {why}.", c * 100.0),
        };
        s.say(&words, body);
    }
    s.say("Exactly this", ink(theme::FAINT));
    let letters: Vec<char> = a.digest().chars().collect();
    let groups: Vec<String> = letters.chunks(8).map(|c| c.iter().collect()).collect();
    let from = s.lines.len();
    s.add(&groups.join(" "), ink(theme::MUTE));
    for line in &mut s.lines[from..] {
        line.vital = true;
    }
    if a.is_approved() {
        approved(app, a, s);
    }
}

/// What leaves the machine, from the report about this very tree.
fn files(app: &App, id: &str, s: &mut Sheet) {
    let Some(report) = app.snap.exports.get(id) else {
        let missing =
            "No list of its files can be read here. Look at the export before you answer.";
        return s.say(missing, ink(theme::INK));
    };
    let held = match report.left_out {
        0 => String::new(),
        n => format!(" {} held back.", count(n, "other")),
    };
    let sent = count(report.files.len(), "file");
    s.say(&format!("It sends {sent}.{held}"), ink(theme::INK));
    for file in report.files.iter().take(FILES) {
        s.add(&file.path, ink(theme::MUTE));
    }
    if report.files.len() > FILES {
        let more = format!("and {} more", report.files.len() - FILES);
        s.add(&more, ink(theme::MUTE));
    }
}

fn approved(app: &App, a: &Approval, s: &mut Sheet) {
    if a.is_handed() {
        return s.say(
            "It was handed to you. Carry it out yourself, then say so:",
            ink(theme::INK),
        );
    }
    let given = match a {
        Approval::Action(x) => x.approval.as_ref(),
        Approval::Release(_) => None,
    };
    let text = |key: &str| given.and_then(|v| v.get(key)).and_then(Value::as_str);
    let who = match text("approved_by") {
        Some("standing_rule") => "Your standing rule approved it",
        _ => "You approved it",
    };
    let left = text("expires").and_then(epoch).map(|t| t - app.now());
    let lasts = match left {
        Some(s) if s > 0.0 => format!(", for {} more.", span(s.floor())),
        Some(_) => ", and that has run out.".to_string(),
        None => ". When that ends cannot be shown here.".to_string(),
    };
    let next = if by_hand(a) {
        "The release program checks it once more, then hands it to you. Wait for that."
    } else {
        "It may be sent at any moment."
    };
    s.say(&format!("{who}{lasts} {next}"), ink(theme::INK));
}
