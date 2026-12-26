//! Nine invented days for the demo, so the range has hills and the replay has something to replay.
//!
//! The harness stamps every event with the present, so the history is written the only way a
//! dated log can be: as lines of `events.jsonl` in a throwaway home, before anything opens it,
//! followed by an ordinary rebuild of the view. Every name and number is made up.

use std::fs;
use std::path::Path;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hx_core::{sha256_hex, Ledger};
use serde_json::{json, Value};

use crate::actions::TuiResult;

/// A line of the campaign: hours before now, event type, writer, data.
type Beat = (f64, &'static str, &'static str, Value);

struct Attempt {
    n: u32,
    ago: f64,
    hours: f64,
    pool: &'static str,
    kind: &'static str,
    statement: &'static str,
    family: &'static str,
    outcome: &'static str,
    mean: f64,
    se: f64,
    jobs: i64,
    summary: &'static str,
}

const ATTEMPTS: &[Attempt] = &[
    Attempt {
        n: 20,
        ago: 206.0,
        hours: 1.4,
        pool: "loop_unroll",
        kind: "build",
        statement: "Unroll the reduction loop",
        family: "claude",
        outcome: "accepted",
        mean: 0.22,
        se: 0.05,
        jobs: 4,
        summary: "Unrolled by four; the remainder loop keeps the exact result.",
    },
    Attempt {
        n: 21,
        ago: 188.0,
        hours: 0.9,
        pool: "cache_tiling",
        kind: "build",
        statement: "Tile the inner reduction by cache line",
        family: "gemini",
        outcome: "level",
        mean: 0.04,
        se: 0.05,
        jobs: 8,
        summary: "Row tiling alone moves nothing; the boundary lanes dominate.",
    },
    Attempt {
        n: 22,
        ago: 171.0,
        hours: 1.1,
        pool: "branch_layout",
        kind: "build",
        statement: "Remove the unpredictable branch in the merge step",
        family: "gpt",
        outcome: "worse",
        mean: -0.14,
        se: 0.05,
        jobs: 4,
        summary: "Conditional moves cost more than the misses they remove.",
    },
    Attempt {
        n: 23,
        ago: 166.0,
        hours: 1.8,
        pool: "branch_layout",
        kind: "build",
        statement: "Remove the unpredictable branch in the merge step",
        family: "claude",
        outcome: "accepted",
        mean: 0.19,
        se: 0.06,
        jobs: 4,
        summary: "Sorting the two hot cases first keeps the predictor right.",
    },
    Attempt {
        n: 24,
        ago: 140.0,
        hours: 0.7,
        pool: "allocator",
        kind: "build",
        statement: "Reuse buffers between calls",
        family: "gemini",
        outcome: "level",
        mean: 0.03,
        se: 0.04,
        jobs: 8,
        summary: "The setup cost eats the gain on small inputs.",
    },
    Attempt {
        n: 25,
        ago: 112.0,
        hours: 1.3,
        pool: "simd_lanes",
        kind: "build",
        statement: "Widen the shuffle at the lane boundary",
        family: "gpt",
        outcome: "stopped",
        mean: -0.05,
        se: 0.07,
        jobs: 2,
        summary: "Stopped at the first look.",
    },
    Attempt {
        n: 26,
        ago: 90.0,
        hours: 0.6,
        pool: "tail_merge",
        kind: "lift",
        statement: "Lift the published tail merge",
        family: "gemini",
        outcome: "accepted",
        mean: 0.27,
        se: 0.06,
        jobs: 3,
        summary: "The published piece holds at two thirds of its claimed size.",
    },
    Attempt {
        n: 27,
        ago: 64.0,
        hours: 1.6,
        pool: "hash_probe",
        kind: "build",
        statement: "Shorten the probe sequence",
        family: "claude",
        outcome: "unresolved",
        mean: 0.11,
        se: 0.09,
        jobs: 8,
        summary: "Eight jobs do not settle it.",
    },
    Attempt {
        n: 28,
        ago: 51.0,
        hours: 1.2,
        pool: "hash_probe",
        kind: "build",
        statement: "Shorten the probe sequence",
        family: "gpt",
        outcome: "accepted",
        mean: 0.16,
        se: 0.06,
        jobs: 4,
        summary: "Robin Hood displacement halves the longest probe.",
    },
];

/// `(id, hours ago, pool, value, standard error, jobs, statement)`
const PRICES: &[(&str, f64, &str, f64, f64, i64, &str)] = &[
    (
        "c20",
        212.0,
        "loop_unroll",
        0.35,
        0.05,
        4,
        "Loop overhead in the reduction",
    ),
    (
        "c21",
        196.0,
        "cache_tiling",
        0.61,
        0.06,
        4,
        "Cache misses in the inner reduction",
    ),
    (
        "c22",
        176.0,
        "branch_layout",
        0.47,
        0.09,
        3,
        "Mispredicted branches in the merge step",
    ),
    (
        "c23",
        146.0,
        "allocator",
        0.28,
        0.04,
        4,
        "Allocation between calls",
    ),
    (
        "c24",
        120.0,
        "warm_start",
        0.80,
        0.27,
        2,
        "Cold start, from two jobs only",
    ),
    (
        "c25",
        70.0,
        "hash_probe",
        0.39,
        0.07,
        4,
        "Probe length in the lookup",
    ),
    (
        "c26",
        40.0,
        "io_batching",
        0.16,
        0.06,
        3,
        "Small writes at the end of a run",
    ),
];

fn campaign(artifact: &str, brief: &str) -> Vec<Beat> {
    let lock = sha256_hex(b"demo-judge-lock-v1");
    let mut beats: Vec<Beat> = Vec::new();
    for &(id, ago, pool, value, se, jobs, statement) in PRICES {
        beats.push((ago, "claim.added", "bench", json!({
            "id": id, "kind": "price", "statement": statement, "origin": "measured", "base": "b1",
            "class": "private", "removed": pool, "value": value, "se": se, "jobs": jobs, "pool": pool,
        })));
    }
    for a in ATTEMPTS {
        let (q, l, s, v) = (
            format!("q{}", a.n),
            format!("l{}", a.n),
            format!("s{}", a.n),
            format!("v{}", a.n),
        );
        let (provider, model) = match a.family {
            "claude" => ("claude", "claude-opus-4-6"),
            "gpt" => ("codex", "gpt-5.3-codex"),
            _ => ("agy", "gemini-2.5-pro"),
        };
        let built = sha256_hex(format!("art-{l}").as_bytes());
        let commit = &built[..16];
        let end = a.ago - a.hours;
        beats.push((a.ago + 0.2, "question.created", "owner", json!({
            "id": q, "kind": a.kind, "statement": a.statement, "pool": a.pool, "class": "private",
            "origin": "owner", "unsteered": false, "card_allowance": 3, "goal": "g1", "base": "b1",
        })));
        beats.push((a.ago, "leg.started", "runner", json!({
            "id": l, "question": q, "purpose": "work", "family": a.family, "provider": provider,
            "model": model, "tool_version": "demo-1.0", "base": "b1", "commit": "a1b2c3d4e5f60001",
            "brief": brief, "session": format!("sess-{l}"),
        })));
        beats.push((
            end + 0.5,
            "artifact.built",
            "bench",
            json!({
                "hash": built, "commit": commit, "use": "candidate", "exact": true,
                "toolchain": "rustc 1.100.1", "flags": "-O3",
            }),
        ));
        beats.push((
            end + 0.4,
            "series.opened",
            "bench",
            json!({
                "id": s, "use": "candidate", "question": q, "leg": l, "base": "b1",
                "base_artifact": artifact, "artifact": built, "evaluator_id": "eval-1",
                "protocol_version": 1, "judge_lock": lock,
            }),
        ));
        beats.push((end + 0.1, "verdict.recorded", "bench", json!({
            "id": v, "series": s, "outcome": a.outcome, "mean": a.mean, "se": a.se,
            "jobs_used": a.jobs, "jobs": ["j1", "j2", "j3", "j4"],
            "plan": {"min_effect": 0.15, "alpha": 0.05}, "protocol_version": 1, "judge_lock": lock,
            "origin": "measured", "rung": "local",
        })));
        beats.push((
            end,
            "leg.ended",
            "runner",
            json!({
                "id": l, "state": "closed", "end_class": "OK", "commit": commit,
                "result": sha256_hex(&summary_blob(a)), "agent_seconds": a.hours * 3600.0,
            }),
        ));
        beats.push((
            end - 0.05,
            "question.changed",
            "supervisor",
            json!({"id": q, "state": "closed"}),
        ));
    }
    beats.push((139.0, "claim.added", "runner", json!({
        "id": "c27", "kind": "closure", "statement": "Buffer reuse between calls does not pay",
        "origin": "derived", "leg": "l24", "base": "b1", "class": "private", "pool": "allocator",
        "scope": "form", "form": "one arena per call site", "evidence": ["v24"], "verdict": "v24",
        "killed_by": "the setup cost eats the gain on small inputs", "depends_on": ["c23"],
    })));
    beats.sort_by(|a, b| b.0.total_cmp(&a.0));
    beats
}

fn summary_blob(a: &Attempt) -> Vec<u8> {
    let answer = if a.outcome == "unresolved" {
        "partial"
    } else {
        "decisive"
    };
    json!({
        "answer": answer, "summary": a.summary, "evidence": [format!("v{}", a.n)],
        "cards": [], "surprises": [], "unfinished": "",
    })
    .to_string()
    .into_bytes()
}

/// Spreads the freshly seeded ledger over the last nine days and slips the campaign into it.
pub fn backdate(home: &Path) -> TuiResult<()> {
    let ledger = Ledger::open(home)?;
    let brief =
        ledger.store_blob(b"# Brief\n\nTake the pool to its measured ceiling on base b1.\n")?;
    for a in ATTEMPTS {
        ledger.store_blob(&summary_blob(a))?;
    }
    let log = ledger.events_path().to_path_buf();
    drop(ledger);

    let seeded: Vec<Value> = fs::read_to_string(&log)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let kind = |e: &Value| e["type"].as_str().unwrap_or_default().to_string();
    let artifact = seeded
        .iter()
        .find(|e| kind(e) == "artifact.built")
        .and_then(|e| e["data"]["hash"].as_str())
        .unwrap_or_default()
        .to_string();

    // Three acts: the ground, the campaign, and the last day as it was seeded.
    let first_question = seeded
        .iter()
        .position(|e| kind(e) == "question.created")
        .unwrap_or(seeded.len());
    let mut acts: Vec<(f64, Value)> = Vec::new();
    let mut present = Vec::new();
    for e in &seeded[..first_question] {
        if matches!(
            kind(e).as_str(),
            "control.changed" | "heartbeat.sent" | "bar.read" | "release.changed"
        ) {
            present.push(e.clone());
        } else {
            acts.push((216.0, e.clone()));
        }
    }
    for (ago, event_type, by, data) in campaign(&artifact, &brief) {
        acts.push((
            ago,
            json!({"v": seeded[0]["v"], "type": event_type, "by": by, "data": data}),
        ));
    }
    let work: Vec<&Value> = seeded[first_question..].iter().collect();
    let last_leg = work
        .iter()
        .rposition(|e| {
            matches!(
                kind(e).as_str(),
                "leg.started" | "leg.ended" | "verdict.recorded" | "claim.added"
            )
        })
        .unwrap_or(0);
    for (i, e) in work.iter().enumerate() {
        // The last day: legs a couple of hours apart, the newest still running.
        let ago = if i <= last_leg {
            30.0 * (1.0 - i as f64 / (last_leg + 1) as f64).powf(1.3) + 0.6
        } else {
            0.05
        };
        acts.push((ago, (*e).clone()));
    }
    acts.extend(present.into_iter().map(|e| (0.0, e)));

    let now = Utc::now();
    let mut last: Option<DateTime<Utc>> = None;
    let mut text = String::new();
    for (i, (ago, mut event)) in acts.into_iter().enumerate() {
        let mut at = now - Duration::seconds((ago * 3600.0) as i64);
        if let Some(prev) = last {
            at = at.max(prev);
        }
        last = Some(at);
        event["seq"] = json!(i as u64 + 1);
        event["ts"] = json!(at.to_rfc3339_opts(SecondsFormat::Millis, true));
        text.push_str(&event.to_string());
        text.push('\n');
    }
    fs::write(&log, text)?;
    Ledger::open(home)?.rebuild()?;
    Ok(())
}
