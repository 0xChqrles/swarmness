//! Writes one invented home per kind of goal, for looking at the screens. No model, no pack run.
//!
//! `cargo run -p hx-tui --example goals -- OUT_DIR` makes OUT_DIR/{taste,world,feature,draft,planned,finished,two}.
//! Every event goes through `Ledger::append`, so the ledger's own rules hold. Then the times are
//! moved into the past, as the demo does, and the view is rebuilt.

use std::fs;
use std::path::Path;

use chrono::{Duration, SecondsFormat, Utc};
use hx_core::{
    adopt_measurement_plan, parse_and_validate_charter, record_charter, sha256_hex,
    validate_measurement_plan, Ledger,
};
use serde_json::{json, Value};

type R<T> = Result<T, Box<dyn std::error::Error>>;

struct Home {
    ledger: Ledger,
    /// Hours ago of each event, in order.
    ago: Vec<f64>,
    now: f64,
    n: u32,
}

impl Home {
    fn open(dir: &Path) -> R<Self> {
        fs::create_dir_all(dir)?;
        Ok(Self {
            ledger: Ledger::open(dir)?,
            ago: Vec::new(),
            now: 200.0,
            n: 0,
        })
    }
    fn at(&mut self, hours_ago: f64) {
        self.sync();
        self.now = hours_ago;
    }
    /// What helpers of the core appended happened now too.
    fn sync(&mut self) {
        let n = self.ledger.all_events().expect("events").len();
        self.ago.resize(n, self.now);
    }
    fn add(&mut self, kind: &str, by: &str, data: Value) -> R<()> {
        self.ledger.append(kind, by, data)?;
        self.sync();
        Ok(())
    }
    fn close(mut self) -> R<()> {
        self.sync();
        let log = self.ledger.events_path().to_path_buf();
        let home = self.ledger.home_dir().to_path_buf();
        drop(self.ledger);
        let now = Utc::now();
        let mut text = String::new();
        for (line, ago) in fs::read_to_string(&log)?.lines().zip(&self.ago) {
            let mut e: Value = serde_json::from_str(line)?;
            let at = now - Duration::milliseconds((ago * 3_600_000.0) as i64);
            e["ts"] = json!(at.to_rfc3339_opts(SecondsFormat::Millis, true));
            text.push_str(&format!("{e}\n"));
        }
        fs::write(&log, text)?;
        // No trials stand behind these verdicts, so they do not replay. The demo has the same limit.
        Ledger::open(&home)?.rebuild()?;
        // The owner last looked 20 hours ago.
        let seen = (now - Duration::hours(20)).timestamp_millis() as f64 / 1000.0;
        fs::write(
            home.join("tui-seen.json"),
            json!({ "seen": seen }).to_string(),
        )?;
        Ok(())
    }

    fn running(&mut self) -> R<()> {
        self.at(0.02);
        let until = (Utc::now() + Duration::hours(12)).to_rfc3339();
        self.add(
            "control.changed",
            "owner",
            json!({"control": "lease", "active": true, "until": until}),
        )?;
        self.add("heartbeat.sent", "supervisor", json!({"state": "running"}))
    }

    /// Charter, plan, adoption, suite, lock and first tree. Returns the lock.
    fn goal(&mut self, g: &str, kind: &str, charter: &str, plan: &str) -> R<String> {
        record_charter(&mut self.ledger, g, charter, "owner")?;
        let blob = self.ledger.store_blob(plan.as_bytes())?;
        let valid = validate_measurement_plan(&parse_and_validate_charter(charter)?, plan)?;
        let (m, k) = (format!("m-{g}"), format!("k-{g}"));
        self.add(
            "plan.recorded",
            "runner",
            json!({"id": m, "goal": g, "kind": kind, "plan": blob, "valid": true}),
        )?;
        adopt_measurement_plan(&mut self.ledger, g, &m, &k, 1, &valid, "owner")?;
        let lock = sha256_hex(format!("lock-{g}").as_bytes());
        for (state, by) in [
            ("building", "runner"),
            ("tested", "bench"),
            ("locked", "owner"),
        ] {
            self.add(
                "judge.changed",
                by,
                json!({"id": k, "goal": g, "state": state, "kind": kind,
                "version": 1, "lock_hash": lock, "audit_uses_max": 20}),
            )?;
        }
        // The bench stores the pack's own file with this event. It is where the unit is kept.
        let unit = match kind {
            "blocks" => "follows",
            "pairwise" => "preference",
            _ => "share of checks",
        };
        let config = self
            .ledger
            .store_blob(format!("[pack]\nname = \"p\"\nunit = \"{unit}\"\n").as_bytes())?;
        self.add("pack.loaded", "bench", json!({"pack_hash": g, "protocol_version": 1, "judge_kind": kind, "judge_lock": lock, "config": config}))?;
        let art = sha256_hex(format!("base-{g}").as_bytes());
        self.add("artifact.built", "bench", json!({"hash": art, "commit": format!("c-{g}"), "use": "base", "exact": true, "toolchain": "t", "flags": ""}))?;
        self.add("base.changed", "bench", json!({"id": format!("b-{g}"), "commit": format!("c-{g}"), "artifact": art,
            "origin": "ours", "lineage": "main", "pieces": [], "class": "private", "owner_confirmed": true, "audit": "pass"}))?;
        Ok(lock)
    }

    fn ask(&mut self, g: &str, kind: &str, pool: Option<&str>, statement: &str) -> R<String> {
        self.n += 1;
        let q = format!("q{}", self.n);
        self.add("question.created", "owner", json!({"id": q, "kind": kind, "statement": statement, "pool": pool,
            "class": "private", "origin": "owner", "unsteered": false, "card_allowance": 3, "goal": g}))?;
        Ok(q)
    }

    fn leg(&mut self, q: &str, g: &str, family: &str, says: Option<&str>) -> R<String> {
        let l = q.replace('q', "l");
        let tool = match family {
            "gpt" => "codex",
            "gemini" => "agy",
            f => f,
        };
        let brief = self.ledger.store_blob(b"# Brief")?;
        self.add("leg.started", "runner", json!({"id": l, "question": q, "purpose": "work", "family": family, "provider": tool,
            "model": "stub", "tool_version": "0", "base": format!("b-{g}"), "commit": "c0", "brief": brief, "session": "s"}))?;
        let Some(says) = says else {
            self.add(
                "leg.changed",
                "runner",
                json!({"id": l, "state": "running"}),
            )?;
            self.add(
                "question.changed",
                "supervisor",
                json!({"id": q, "state": "active"}),
            )?;
            return Ok(l);
        };
        self.now -= 1.0;
        let result = self.ledger.store_blob(&serde_json::to_vec(
            &json!({"answer": "improved", "summary": says,
            "evidence": [], "cards": [], "surprises": [], "unfinished": ""}),
        )?)?;
        self.add("leg.ended", "runner", json!({"id": l, "state": "closed", "end_class": "DONE", "result": result, "agent_seconds": 1800.0}))?;
        self.add(
            "question.changed",
            "supervisor",
            json!({"id": q, "state": "closed"}),
        )?;
        Ok(l)
    }

    /// A question, its leg and its verdict.
    fn tried(&mut self, g: &str, lock: &str, how: (&str, &str), t: Try) -> R<()> {
        self.at(t.0);
        let q = self.ask(g, "build", t.1, t.2)?;
        let l = self.leg(&q, g, t.3, Some(t.7))?;
        let art = sha256_hex(l.as_bytes());
        self.add("artifact.built", "bench", json!({"hash": art, "commit": l, "use": "candidate", "exact": true, "toolchain": "t", "flags": ""}))?;
        let s = q.replace('q', "s");
        self.add("series.opened", "bench", json!({"id": s, "use": "candidate", "question": q, "leg": l, "base": format!("b-{g}"),
            "base_artifact": sha256_hex(format!("base-{g}").as_bytes()), "artifact": art, "evaluator_id": "e", "protocol_version": 1, "judge_lock": lock}))?;
        self.add("verdict.recorded", "bench", json!({"id": q.replace('q', "v"), "series": s, "outcome": t.4, "mean": t.5, "se": t.6,
            "jobs": ["j1", "j2", "j3", "j4"], "plan": {"accept_se": 2.0}, "protocol_version": 1, "judge_lock": lock,
            "origin": how.0, "rung": how.1}))?;
        if let ("measured", "accepted") = (how.0, t.4) {
            // The champion's own trial holds where the goal stands: a score, and how many checks.
            let passed: u32 =
                t.7.split(' ')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
            let j = q.replace('q', "j");
            self.add(
                "job.created",
                "bench",
                json!({"id": j, "series": s, "state": "done", "priority": 3, "commit": l}),
            )?;
            self.add("trial.recorded", "bench", json!({"id": q.replace('q', "t"), "job": j, "index": 1, "arm": "c", "role": "candidate",
                "artifact": art, "lead_in": false, "score": f64::from(passed) / 40.0, "counters": {"timed": {"passed": passed, "of": 40}}}))?;
            self.add("base.changed", "bench", json!({"id": q.replace('q', "b"), "commit": l, "artifact": art, "origin": "ours", "lineage": "main",
                "parent": format!("b-{g}"), "verdict": q.replace('q', "v"), "pieces": [], "class": "private", "owner_confirmed": true, "audit": "pass"}))?;
        }
        Ok(())
    }
}

/// Hours ago, pool, statement, family, outcome, mean, error, what the leg says.
type Try<'a> = (
    f64,
    Option<&'a str>,
    &'a str,
    &'a str,
    &'a str,
    f64,
    f64,
    &'a str,
);

const TASTE: &str = r#"
[goal]
statement = "Write a short story collection that I prefer to the anchors."
taste_of = "owner"
horizon = "2027-03-01T00:00:00Z"
class = "private"
[done]
text = "I prefer the collection to the anchors, blind, on most stories."
[budget]
quota_share = { claude = 0.5, codex = 0.5 }
grading_share = 0.3
owner_minutes_per_week = 120
money = 0
"#;
const TASTE_PLAN: &str = r#"
[plan]
goal = "g1"
kind = "pairwise"
summary = "Blind comparison with the champion."
[[metric]]
id = "preference_vs_anchors"
rung = "outcome"
origin = "owner"
[[metric]]
id = "preference_vs_champion"
rung = "local"
origin = "graded"
[[stage]]
id = "compare"
type = "metric"
part = "working"
metric = "preference_vs_champion"
decides = true
needs = "graders"
cost = { sessions = 2 }
[decision]
smallest_gain = 0.10
planned_job_error = 0.10
pairs_per_job = 12
agreement_min = 0.70
done_rule = { metric = "preference_vs_anchors", op = ">=", value = 0.6, origin = "owner", rung = "outcome" }
[[planted]]
id = "better"
made_by = "variants/better"
expect = "better"
[[planted]]
id = "worse"
made_by = "variants/worse"
expect = "worse"
[[exploit]]
id = "none"
mechanism = "none known"
guard = "none"
[[blind_spot]]
id = "long_arc"
text = "Whether the collection works as a whole."
direction = "under"
[anchors]
test_pairs = 30
fit_pairs = 10
retest_pairs = 5
audit_pairs = 8
pilot_items = 6
[audit]
uses_max = 20
sources = ["owner"]
"#;

const WORLD: &str = r#"
[goal]
statement = "Grow the simulated account to 5,000 subscribers by day 90."
horizon = "2027-04-01T00:00:00Z"
class = "private"
[done]
text = "Reach at least 5,000 observed subscribers by day 90."
[budget]
owner_minutes_per_week = 30
money = 0
[[action]]
type = "post"
mode = "manual"
max_per_day = 3
max_total = 90
"#;
const WORLD_PLAN: &str = r#"
[plan]
goal = "g2"
kind = "blocks"
summary = "Alternated blocks of three posts."
[[metric]]
id = "subscribers"
rung = "outcome"
origin = "observed"
[[metric]]
id = "follows_24h"
rung = "leading"
origin = "observed"
[[stage]]
id = "follows_24h"
type = "metric"
part = "working"
cmd = "./observe"
metric = "follows_24h"
decides = true
needs = "world"
[decision]
smallest_gain = 4.0
planned_job_error = 12.0
done_rule = { metric = "subscribers", op = ">=", value = 5000.0, origin = "observed", rung = "outcome" }
[[planted]]
id = "better"
made_by = "variants/best"
expect = "better"
[[planted]]
id = "worse"
made_by = "variants/worse"
expect = "worse"
[[exploit]]
id = "bait"
mechanism = "clickbait"
guard = "none"
[[blind_spot]]
id = "shift"
text = "The audience can change."
direction = "over"
[audit]
uses_max = 20
sources = ["owner"]
"#;

const FEATURE: &str = r#"
[goal]
statement = "Add CSV export"
class = "private"
[done]
text = "I can export any report as a CSV file that opens in a spreadsheet, and nothing else changes."
[budget]
owner_minutes_per_week = 30
money = 0
"#;
const FEATURE_PLAN: &str = r#"
[plan]
goal = "g3"
kind = "program"
summary = "Forty checks of the export, and the tests the repository already has."
[[metric]]
id = "checks_passed"
rung = "outcome"
origin = "measured"
[[stage]]
id = "old_tests"
type = "gate"
part = "working"
cmd = "judge/old_tests"
needs = "none"
[[stage]]
id = "checks"
type = "metric"
part = "working"
cmd = "./run"
metric = "checks_passed"
decides = true
needs = "none"
[decision]
smallest_gain = 0.02
planned_job_error = 0.01
done_rule = { metric = "checks_passed", op = ">=", value = 1.0, origin = "measured", rung = "outcome" }
[[planted]]
id = "better"
made_by = "variants/better"
expect = "better"
[[planted]]
id = "worse"
made_by = "variants/worse"
expect = "worse"
[[exploit]]
id = "none"
mechanism = "none known"
guard = "none"
[[blind_spot]]
id = "readable"
text = "Whether the code is easy to read."
direction = "over"
[audit]
uses_max = 20
sources = ["owner"]
"#;

fn taste(h: &mut Home, g: &str) -> R<()> {
    let lock = h.goal(g, "pairwise", TASTE, &TASTE_PLAN.replace("g1", g))?;
    let mut items = Vec::new();
    for (i, text) in [
        "The ferry left without its lights on, and nobody on the quay said so.",
        "My aunt kept the clocks at different hours so that somebody was always early.",
        "It rained on the day the bakery reopened, which the baker took personally.",
        "He had sold the piano twice before anyone asked whose it was.",
    ]
    .iter()
    .enumerate()
    {
        items.push(json!({"id": format!("it-{i}"), "blob": h.ledger.store_blob(text.as_bytes())?, "source": "x", "lineage": "main"}));
    }
    let mut pairs = vec![
        json!({"id": "p01", "a": "it-0", "b": "it-1", "use": "fresh"}),
        json!({"id": "p02", "a": "it-2", "b": "it-3", "use": "fresh"}),
    ];
    pairs.extend(
        (1..=30)
            .map(|i| json!({"id": format!("t{i:02}"), "a": "it-0", "b": "it-2", "use": "test"})),
    );
    pairs.extend((1..=12).map(
        |i| json!({"id": format!("promo-{i:02}"), "a": "it-1", "b": "it-3", "use": "promotion"}),
    ));
    h.add(
        "anchors.recorded",
        "bench",
        json!({"id": "n1", "goal": g, "hash": "h", "items": items, "pairs": pairs}),
    )?;
    for i in 1..=30 {
        let choice = if i % 3 == 0 { "b" } else { "a" };
        h.add("rating.recorded", "owner", json!({"set": "n1", "pair": format!("t{i:02}"), "choice": choice, "use": "test", "seconds": 50}))?;
    }
    let how = ("graded", "local");
    for t in [
        (
            120.0,
            Some("opening"),
            "Open each story in the middle of a scene",
            "claude",
            "accepted",
            0.31,
            0.144,
            "Every story now starts on an action.",
        ),
        (
            96.0,
            Some("pacing"),
            "Cut every paragraph that only explains",
            "gpt",
            "unresolved",
            0.12,
            0.144,
            "Shorter by a fifth.",
        ),
        (
            60.0,
            Some("ending"),
            "End one beat earlier",
            "gemini",
            "worse",
            -0.33,
            0.144,
            "The last line of each story is gone.",
        ),
        (
            12.0,
            Some("ending"),
            "Let the last line answer the first",
            "claude",
            "accepted",
            0.33,
            0.144,
            "Each ending now returns to its opening image.",
        ),
    ] {
        h.tried(g, &lock, how, t)?;
    }
    h.at(8.0);
    // The owner's own blind check of the new collection: 10 of 12 for the new one.
    for i in 1..=12 {
        let choice = if i <= 10 { "a" } else { "b" };
        h.add("rating.recorded", "owner", json!({"set": "n1", "pair": format!("promo-{i:02}"), "choice": choice, "use": "promotion", "seconds": 60}))?;
    }
    h.at(2.0);
    let q = h.ask(g, "build", Some("pacing"), "Vary the length of the stories")?;
    h.leg(&q, g, "gpt", None)?;
    Ok(())
}

fn world(h: &mut Home, g: &str) -> R<()> {
    let lock = h.goal(g, "blocks", WORLD, &WORLD_PLAN.replace("g2", g))?;
    let mut n = 0;
    for day in 0..8 {
        h.at(190.0 - 24.0 * f64::from(day));
        n += 1;
        h.add("observation.recorded", "watcher", json!({"id": format!("o{n}"), "metric": "subscribers", "value": 1000.0 + 31.0 * f64::from(day * day), "source": "interface"}))?;
        let a = format!("a{}", day + 1);
        let payload = sha256_hex(a.as_bytes());
        let state = if day == 7 { "staged" } else { "done" };
        h.add("action.changed", "release", json!({"id": a, "goal": g, "type": "post", "mode": "manual", "payload": payload, "state": state, "canary": false}))?;
        if day < 7 {
            n += 1;
            h.add("observation.recorded", "watcher", json!({"id": format!("o{n}"), "metric": "follows_24h", "value": 20.0 + f64::from(day), "source": "interface", "action": a, "horizon_s": 86400}))?;
        }
    }
    let how = ("observed", "leading");
    for t in [
        (
            150.0,
            Some("topics"),
            "Post about one subject for a week",
            "claude",
            "accepted",
            9.4,
            3.8,
            "One subject, three angles.",
        ),
        (
            90.0,
            Some("cadence"),
            "Post in the evening",
            "gpt",
            "unresolved",
            3.1,
            4.2,
            "Same posts, five hours later.",
        ),
        (
            14.0,
            Some("framing"),
            "Start each post with the result",
            "gemini",
            "accepted",
            12.0,
            4.4,
            "The first line says what was found.",
        ),
    ] {
        h.tried(g, &lock, how, t)?;
    }
    h.at(3.0);
    let q = h.ask(
        g,
        "build",
        Some("topics"),
        "Answer the questions readers left",
    )?;
    h.leg(&q, g, "claude", None)?;
    Ok(())
}

fn feature(h: &mut Home, g: &str) -> R<()> {
    let lock = h.goal(g, "program", FEATURE, &FEATURE_PLAN.replace("g3", g))?;
    let how = ("measured", "outcome");
    for t in [
        (
            30.0,
            None,
            "Write rows and headers as CSV",
            "claude",
            "accepted",
            0.45,
            0.005,
            "18 of 40 checks pass: rows, headers and commas.",
        ),
        (
            22.0,
            None,
            "Quote cells that hold a comma, a quote or a line break",
            "gpt",
            "accepted",
            0.25,
            0.005,
            "28 of 40 checks pass.",
        ),
        (
            15.0,
            None,
            "Stream large reports",
            "gemini",
            "level",
            0.0,
            0.005,
            "No check covers it.",
        ),
        (
            6.0,
            None,
            "Add the export button and the command",
            "claude",
            "accepted",
            0.2,
            0.005,
            "36 of 40 checks pass.",
        ),
    ] {
        h.tried(g, &lock, how, t)?;
    }
    h.at(1.0);
    let q = h.ask(
        g,
        "build",
        None,
        "Write dates and numbers the way spreadsheets read them",
    )?;
    h.leg(&q, g, "gpt", None)?;
    h.ask(g, "build", None, "Keep a report with no rows from failing")?;
    Ok(())
}

fn draft(h: &mut Home, g: &str) -> R<()> {
    record_charter(&mut h.ledger, g, FEATURE, "owner")?;
    h.at(0.8);
    for family in ["claude", "gpt"] {
        let q = h.ask(
            g,
            "measure-design",
            None,
            "How should progress on “Add CSV export” be measured?",
        )?;
        h.leg(&q, g, family, None)?;
    }
    Ok(())
}

/// The same draft once both plans are in.
fn planned(h: &mut Home, g: &str) -> R<()> {
    record_charter(&mut h.ledger, g, FEATURE, "owner")?;
    for (family, plan) in [("claude", "m1"), ("gpt", "m2")] {
        h.at(5.0);
        let q = h.ask(
            g,
            "measure-design",
            None,
            "How should progress on “Add CSV export” be measured?",
        )?;
        let l = h.leg(
            &q,
            g,
            family,
            Some("Forty checks of the export, beside the tests that exist."),
        )?;
        let blob = h
            .ledger
            .store_blob(FEATURE_PLAN.replace("g3", g).as_bytes())?;
        h.add("plan.recorded", "runner", json!({"id": plan, "goal": g, "kind": "program", "plan": blob, "leg": l, "valid": true}))?;
    }
    Ok(())
}

/// Every check passes.
fn finished(h: &mut Home, g: &str) -> R<()> {
    let lock = h.goal(g, "program", FEATURE, &FEATURE_PLAN.replace("g3", g))?;
    h.tried(
        g,
        &lock,
        ("measured", "outcome"),
        (
            6.0,
            None,
            "Write the export",
            "claude",
            "accepted",
            1.0,
            0.005,
            "40 of 40 checks pass.",
        ),
    )
}

fn main() -> R<()> {
    let out = std::env::args().nth(1).ok_or("OUT_DIR")?;
    write(Path::new(&out), &[])
}

/// Writes the homes of `only` under `out`, or all of them. The tests use it too.
pub fn write(out: &Path, only: &[&str]) -> R<()> {
    type Fill = fn(&mut Home, &str) -> R<()>;
    let homes: [(&str, &[(Fill, &str)]); 7] = [
        ("taste", &[(taste, "g1")]),
        ("world", &[(world, "g1")]),
        ("feature", &[(feature, "g1")]),
        ("draft", &[(draft, "g1")]),
        ("planned", &[(planned, "g1")]),
        ("finished", &[(finished, "g1")]),
        ("two", &[(world, "g1"), (taste, "g2")]),
    ];
    for (name, goals) in homes {
        if !only.is_empty() && !only.contains(&name) {
            continue;
        }
        let mut h = Home::open(&out.join(name))?;
        for (fill, g) in goals {
            h.at(200.0);
            fill(&mut h, g).map_err(|e| format!("{name}: {e}"))?;
        }
        h.running()?;
        h.close()?;
        println!("{}", out.join(name).display());
    }
    Ok(())
}
