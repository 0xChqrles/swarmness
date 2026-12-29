//! The owner's accounts (contract of the alpha, sections 5.2 and 6). No vendor tool and no
//! sign-in: three scripts stand in for the tools, and `hx-stub` for their sessions.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock, RwLock};

use chrono::{DateTime, TimeDelta, Utc};
use hx_adapters::accounts::{
    after, choose_keeper, connect, find_present, how_it_ended, keeper_choice, load, models,
    note_billing, note_limits, note_no_answer, percent_left, pick, read_limits, remember_name,
    remove, rename, select, whose, Account, Closed, Connecting, KeeperChoice, Limits, Pick,
    RealTools, Removal, Tools, Want, BILLED, FIVE_HOURS, NO_NUMBER, STOPPED_EARLY, VENDORS, WEEK,
};
use hx_adapters::adapter::run_command_with_timeout;
use hx_adapters::agy::parse_agy_usage_json;
use hx_adapters::claude::parse_claude_usage;
use hx_adapters::codex::{parse_codex_rate_limits_response, CodexAdapter, CodexAdapterConfig};
use hx_adapters::stream::Billing;
use hx_adapters::types::PAID_UNSAID;
use hx_adapters::{
    is_forbidden_api_key_var, parse_agy_stream, parse_claude_stream, parse_codex_stream, Adapter,
    NormalEventKind, ParsedStream, ProviderKind, QuotaProbeRow, TestClock, PAID_USAGE,
};
use hx_core::keeper::SessionEnd;
use serde_json::json;
use tempfile::TempDir;

fn at(minutes: i64) -> DateTime<Utc> {
    "2027-01-10T12:00:00Z".parse::<DateTime<Utc>>().unwrap() + TimeDelta::minutes(minutes)
}

fn account(id: &str, used: Option<f64>) -> Account {
    let vendor = match id.split('-').next().unwrap() {
        "claude" => ProviderKind::Claude,
        "codex" => ProviderKind::Codex,
        _ => ProviderKind::Agy,
    };
    Account {
        id: id.to_string(),
        vendor,
        signed_in: true,
        signed_in_at: None,
        signed_out_at: None,
        already_here: false,
        selected: true,
        stop: false,
        removal: None,
        name: None,
        limits: Limits {
            used,
            ..Default::default()
        },
    }
}

fn closed(mut a: Account, model: &str, until: DateTime<Utc>) -> Account {
    let why = "limit reached".to_string();
    a.limits
        .closed
        .insert(model.to_string(), Closed { until, why });
    a
}

fn want(words: &str) -> Option<Want> {
    Some(Want::read(words).unwrap())
}

// --- the choice ----------------------------------------------------------------------------

fn choose(all: &[Account], running: &[(&str, usize)], want: Option<Want>) -> Pick {
    let running = running.iter().map(|(id, n)| (id.to_string(), *n)).collect();
    pick(all, &running, want.as_ref(), at(0))
}

fn waits(until: Option<DateTime<Utc>>, why: &str) -> Pick {
    let why = why.to_string();
    Pick::Wait { until, why }
}

fn used(id: &str) -> Pick {
    Pick::Use(id.to_string())
}

#[test]
fn the_account_with_the_fewest_sessions_is_taken_and_then_the_least_used() {
    let three = [
        account("claude-1", Some(0.6)),
        account("claude-2", Some(0.2)),
        account("codex-1", Some(0.4)),
    ];
    assert_eq!(choose(&three, &[], None), used("claude-2"));
    let one_each = [("claude-1", 1), ("claude-2", 1), ("codex-1", 1)];
    assert_eq!(choose(&three, &one_each[1..], None), used("claude-1"));
    assert_eq!(choose(&three, &one_each, None), used("claude-2"));
    // There is no number of sessions that is too many.
    assert_eq!(
        choose(&three[..1], &[("claude-1", 40)], None),
        used("claude-1")
    );

    assert_eq!(
        choose(&[], &[], None),
        Pick::Never("no account is selected".to_string())
    );

    // An unknown part, and one from before a reset, count as nothing used.
    let mut reset = account("claude-1", Some(0.9));
    reset.limits.resets_at = Some(at(-1));
    let pair = [account("codex-1", Some(0.1)), reset];
    assert_eq!(choose(&pair, &[], None), used("claude-1"));
    let pair = [account("codex-1", Some(0.1)), account("codex-2", None)];
    assert_eq!(choose(&pair, &[], None), used("codex-2"));

    // Equal parts: the one that has rested longest.
    let mut pair = [account("claude-1", None), account("claude-2", None)];
    pair[0].limits.last_start = Some(at(-5));
    pair[1].limits.last_start = Some(at(-9));
    assert_eq!(choose(&pair, &[], None), used("claude-2"));
    pair[0].limits.last_start = None;
    assert_eq!(choose(&pair, &[], None), used("claude-1"));
}

#[test]
fn a_vendor_or_one_account_can_be_named() {
    let three = [
        account("claude-1", Some(0.6)),
        account("claude-2", Some(0.2)),
        account("codex-1", Some(0.1)),
    ];
    assert_eq!(choose(&three, &[], want("codex")), used("codex-1"));
    assert_eq!(choose(&three, &[], want("claude")), used("claude-2"));
    let busy = [("claude-1", 3)];
    assert_eq!(
        choose(&three, &busy, want("claude-1/big")),
        used("claude-1")
    );
    let never = |why: &str| Pick::Never(why.to_string());
    assert_eq!(
        choose(&three, &[], want("agy")),
        never("no account of agy is selected")
    );
    assert_eq!(
        choose(&three, &[], want("claude-3")),
        never("there is no account claude-3 that the owner selected")
    );
    for odd in [
        "",
        "other",
        "other-1",
        "claude-",
        "claude-01",
        "claude-+1",
        "claude/",
        "claude/-x",
        "/x",
    ] {
        assert_eq!(Want::read(odd), None, "{odd:?}");
    }
}

#[test]
fn a_closed_account_waits_until_it_opens() {
    // A limit closes the model as it was named, and no other.
    let one = [closed(account("claude-1", None), "big", at(90))];
    assert_eq!(
        choose(&one, &[], want("claude/big")),
        waits(Some(at(90)), "limit reached")
    );
    assert_eq!(choose(&one, &[], want("claude/small")), used("claude-1"));
    assert_eq!(choose(&one, &[], None), used("claude-1"));
    let over = [closed(account("claude-1", None), "big", at(0))];
    assert_eq!(choose(&over, &[], want("claude/big")), used("claude-1"));

    // All closed: the first one to open says when.
    let both = [
        closed(account("claude-1", None), "", at(90)),
        closed(account("codex-1", None), "", at(30)),
    ];
    assert_eq!(
        choose(&both, &[], None),
        waits(Some(at(30)), "limit reached")
    );

    let mut out = [account("claude-1", None), account("codex-1", Some(0.9))];
    out[0].signed_in = false;
    assert_eq!(choose(&out, &[], None), used("codex-1"));
    assert_eq!(
        choose(&out, &[], want("claude")),
        waits(None, "claude-1 is signed out")
    );
}

/// The tool of an account whose vendor bills what comes after the plan was asked then.
fn paid(id: &str, limits: &[QuotaProbeRow], minutes: i64) -> Account {
    let mut a = account(id, None);
    let answer = [&[row(PAID_USAGE, None, None)], limits].concat();
    note_limits(&mut a, &answer, at(minutes));
    assert!(a.limits.is_paid);
    a
}

#[test]
fn an_account_that_could_cost_more_is_used_inside_its_plan() {
    for vendor in ["claude", "codex"] {
        let id = format!("{vendor}-1");
        let with = |five: f64, week: f64| {
            let five = row("five_hour", Some(five), Some(at(60)));
            [paid(
                &id,
                &[five, row("week", Some(week), Some(at(900)))],
                -1,
            )]
        };
        assert_eq!(choose(&with(0.89, 0.89), &[], None), used(&id));
        // Whichever limit it is, for every model, until that one starts again.
        for named in [None, want(&id), want(&format!("{id}/big@high"))] {
            let stopped = |minutes| waits(Some(at(minutes)), STOPPED_EARLY);
            assert_eq!(choose(&with(0.90, 0.1), &[], named.clone()), stopped(60));
            assert_eq!(choose(&with(0.1, 0.95), &[], named.clone()), stopped(900));
            assert_eq!(choose(&with(0.92, 0.9), &[], named), stopped(900));
        }
        let mut again = with(0.95, 0.1);
        again[0]
            .limits
            .windows
            .get_mut("five_hour")
            .unwrap()
            .resets_at = Some(at(0));
        assert_eq!(choose(&again, &[], None), used(&id), "it has begun again");
        // Another account goes on, and the owner has nothing to repair.
        let pair = [with(0.95, 0.1)[0].clone(), account("agy-1", Some(0.99))];
        assert_eq!(choose(&pair, &[], None), used("agy-1"));
        assert!(want(&id).unwrap().can_be_met(&pair));
        // Without that switch a plan is used to its end.
        let mut free = with(0.99, 0.99);
        free[0].limits.is_paid = false;
        assert_eq!(choose(&free, &[], None), used(&id));
    }
    // An hx from before noted only the fullest.
    let mut old = account("claude-1", Some(0.93));
    (old.limits.is_paid, old.limits.resets_at) = (true, Some(at(30)));
    assert_eq!(
        choose(&[old], &[], None),
        waits(Some(at(30)), STOPPED_EARLY)
    );
    // A limit of a single model says nothing about the others.
    let one = [
        row("week", Some(0.2), None),
        row("seven_day_opus", Some(0.97), None),
    ];
    assert_eq!(
        choose(&[paid("claude-1", &one, -1)], &[], None),
        used("claude-1")
    );
}

#[test]
fn without_a_number_nobody_knows_what_is_left_of_the_plan() {
    let one = [paid("claude-1", &[], -4)];
    assert!(!one[0].is_unread(at(0)));
    assert_eq!(choose(&one, &[], None), waits(Some(at(6)), NO_NUMBER));
    // Ten minutes later the tool is asked again.
    let mut old = [paid("claude-1", &[], -10)];
    assert!(old[0].is_unread(at(0)));
    assert_eq!(choose(&old, &[], None), used("claude-1"));
    note_limits(&mut old[0], &[row("week", Some(0.5), None)], at(0));
    assert!(!old[0].limits.is_paid);
    assert_eq!(old[0].limits.used, Some(0.5));

    // A number counts for ten minutes, whether the tool says nothing or no number.
    let week = [row("week", Some(0.5), Some(at(900)))];
    let silent: [fn(&mut Account, DateTime<Utc>); 2] = [note_no_answer, |a, now| {
        note_limits(a, &[row(PAID_USAGE, None, None)], now)
    }];
    for asks in silent {
        let mut a = paid("claude-1", &week, 0);
        asks(&mut a, at(9));
        assert_eq!(a.outside_plan(at(9)), None);
        asks(&mut a, at(10));
        let closed = a.outside_plan(at(10)).unwrap();
        assert_eq!((closed.until, &*closed.why), (at(20), NO_NUMBER));
    }
    // Elsewhere the last number stays.
    let mut a = account("claude-1", Some(0.5));
    note_no_answer(&mut a, at(500));
    assert_eq!(a.limits.used, Some(0.5));
}

#[test]
fn what_an_answer_leaves_out_or_the_clock_says_does_not_hide_the_end_of_a_plan() {
    let limits = |limits: serde_json::Value, extra: serde_json::Value| {
        let limits = json!({"limits": limits, "extra_usage": extra});
        let report = json!({"usage_report": {"rate_limits": limits}});
        parse_claude_usage(&report.to_string(), at(0)).unwrap()
    };
    let session = |percent: serde_json::Value, resets| {
        json!({"kind": "session", "percent": percent,
        "resets_at": at(resets)})
    };
    let week = json!({"kind": "weekly_all", "percent": 40, "resets_at": at(900)});
    let on = json!({"is_enabled": true});
    let why = |a: &Account| a.outside_plan(at(0)).map(|c| c.why);
    let read = |answer: &[QuotaProbeRow]| {
        let mut a = account("claude-1", None);
        note_limits(&mut a, answer, at(0));
        a
    };

    // 5 hours that are named without a number can be used up. Without number and end there are none.
    let unknown = read(&limits(json!([session(json!(null), 40), week]), on.clone()));
    assert_eq!(why(&unknown).as_deref(), Some(NO_NUMBER));
    let none = json!({"kind": "session", "percent": null, "resets_at": null});
    assert_eq!(why(&read(&limits(json!([none, week]), on.clone()))), None);
    // The clock is fast: the limit that is named now is not over.
    let fast = read(&limits(json!([session(json!(97), -5), week]), on.clone()));
    assert_eq!(why(&fast).as_deref(), Some(STOPPED_EARLY));

    // Only a plain no switches it off.
    let full = json!([session(json!(97), 40), week]);
    let mut a = read(&limits(full.clone(), on));
    note_limits(&mut a, &limits(full.clone(), json!(null)), at(0));
    assert_eq!(why(&a).as_deref(), Some(STOPPED_EARLY));
    note_limits(
        &mut a,
        &limits(full.clone(), json!({"is_enabled": false})),
        at(0),
    );
    assert_eq!(why(&a), None);
    note_limits(&mut a, &limits(full, json!(null)), at(0));
    assert!(!a.limits.is_paid, "nor does it switch it on");
}

#[test]
fn a_model_whose_own_limit_is_used_up_is_closed_where_more_is_billed() {
    let answer = |percent, is_enabled| {
        let limits = json!({"limits": [{"kind": "weekly_all", "percent": 40, "resets_at": at(900)},
            {"kind": "weekly_scoped", "percent": percent, "resets_at": at(700),
                "scope": {"model": {"display_name": "Big 5.2"}}}],
            "extra_usage": {"is_enabled": is_enabled}});
        let report = json!({"usage_report": {"rate_limits": limits}});
        parse_claude_usage(&report.to_string(), at(0)).unwrap()
    };
    let mut all = [account("claude-1", None)];
    let open = used("claude-1");
    note_limits(&mut all[0], &answer(100, true), at(0));
    let shut = waits(Some(at(700)), STOPPED_EARLY);
    for model in ["claude-big-5-2", "claude-big-5-2[1m]", "big"] {
        assert_eq!(choose(&all, &[], want(&format!("claude/{model}"))), shut);
    }
    for other in ["claude", "claude/old", "claude/small-5-2"] {
        assert_eq!(choose(&all, &[], want(other)), open, "{other}");
    }
    // It has room again, or nothing more is billed.
    for (percent, is_paid) in [(20, true), (100, false)] {
        note_limits(&mut all[0], &answer(100, true), at(0));
        note_limits(&mut all[0], &answer(percent, is_paid), at(0));
        assert_eq!(choose(&all, &[], want("claude/big")), open);
    }
}

/// A line that says "billed" need not say which limit is used up.
#[test]
fn a_model_that_was_billed_at_the_end_of_the_plan_opens_with_the_plan() {
    let line = billing(
        json!({"isUsingOverage": true, "status": "allowed", "utilization": null,
        "rateLimitType": null, "resetsAt": null, "unifiedWindows": null}),
    );
    let said = Billing::of(ProviderKind::Claude, &line, at(0)).unwrap();
    let limits = |five| {
        [
            row("five_hour", Some(five), Some(at(60))),
            row("week", Some(0.2), Some(at(900))),
        ]
    };
    // It is on record already, or the reading that follows says it.
    for before in [0.95, 0.5] {
        let mut a = paid("claude-1", &limits(before), -1);
        // Whatever closed it before.
        a = closed(a, "big", at(5));
        assert!(note_billing(&mut a, "big", &said, at(0)));
        assert!(a.is_unread(at(0)), "it is asked before anything starts");
        let until = if before > 0.9 { 60 } else { 900 };
        assert_eq!(a.limits.closed["big"].until, at(until));
        let mut answer = limits(1.0).to_vec();
        answer.push(row(PAID_USAGE, None, None));
        note_limits(&mut a, &answer, at(0));
        let shut = a.beyond_plan("big", at(0)).unwrap();
        assert_eq!((shut.until, &*shut.why), (at(60), BILLED));
    }
    // The model is not in the plan: that does not change with the next 5 hours.
    let mut a = paid("claude-1", &limits(0.1), -1);
    note_billing(&mut a, "big", &said, at(0));
    note_limits(&mut a, &limits(0.1), at(0));
    assert_eq!(a.limits.closed["big"].until, at(900));
}

// --- what a session says about usage that is billed ----------------------------------------------

/// The line of Claude, as it was seen, with other fields.
fn billing(changes: serde_json::Value) -> serde_json::Value {
    let mut info = json!({"status": "allowed_warning", "resetsAt": at(60).timestamp(),
        "rateLimitType": "five_hour", "utilization": 0.91, "overageStatus": "rejected",
        "overageDisabledReason": "org_level_disabled_until", "isUsingOverage": false,
        "unifiedWindows": {
            "five_hour": {"utilization": 0.91, "resetsAt": at(60).timestamp(),
                "status": "allowed_warning"},
            "seven_day": {"utilization": 0.11, "resetsAt": at(900).timestamp(),
                "status": "allowed"}},
        "overageEnabled": true});
    let info_map = info.as_object_mut().unwrap();
    info_map.extend(changes.as_object().unwrap().clone());
    json!({"type": "rate_limit_event", "rate_limit_info": info})
}

#[test]
fn a_session_says_when_it_comes_to_the_end_of_its_plan() {
    // What a line does to an account: whether its session has to end, how long the model is closed,
    // and how long the account is.
    let does = |mut a: Account, line: serde_json::Value| {
        let said = Billing::of(a.vendor, &line, at(0));
        let ends = said.is_some_and(|said| note_billing(&mut a, "big", &said, at(0)));
        let model = a.limits.closed.get("big").cloned();
        let model = model.map(|c| (c.until, c.why));
        (ends, model, a.outside_plan(at(0)).map(|c| c.until))
    };
    let free = || account("claude-1", None);
    let on = || paid("claude-1", &[row("week", Some(0.1), None)], -1);
    let nothing = (false, None, None);
    // The vendor refuses extra usage: nothing can be billed, and the plan is used to its end.
    assert_eq!(does(free(), billing(json!({}))), nothing);
    // It would bill: by its own word, or by what is on record.
    let whole = (false, None, Some(at(60)));
    let allowed = json!({"overageStatus": "allowed"});
    assert_eq!(does(free(), billing(allowed)), whole);
    let unsaid = json!({"overageStatus": "allowed", "overageEnabled": null});
    assert_eq!(does(on(), billing(unsaid.clone())), whole);
    assert_eq!(does(free(), billing(unsaid)), nothing);
    // The limit that is nearly over can be the other one.
    let week = json!({"overageStatus": "allowed", "utilization": 0.2, "unifiedWindows": {
        "seven_day": {"utilization": 0.9, "resetsAt": at(900).timestamp()}}});
    assert_eq!(does(free(), billing(week)), (false, None, Some(at(900))));
    let room = json!({"overageStatus": "allowed", "utilization": 0.89, "unifiedWindows": {}});
    assert_eq!(does(free(), billing(room)), nothing);
    // The limit of one model closes that model.
    let one = json!({"overageStatus": "allowed", "rateLimitType": "seven_day_big",
        "utilization": 0.95, "resetsAt": at(300).timestamp(), "unifiedWindows": {}});
    let model = Some((at(300), STOPPED_EARLY.to_string()));
    assert_eq!(does(on(), billing(one)), (true, model, None));

    // It is billed already: whatever else the line says, on every account.
    let billed = |minutes| Some((at(minutes), BILLED.to_string()));
    let full = json!({"isUsingOverage": true, "status": "rejected", "utilization": null,
        "unifiedWindows": null});
    assert_eq!(
        does(free(), billing(full)),
        (true, billed(60), Some(at(60)))
    );
    // The plan has room: this model is not in it, and not after the next 5 hours either.
    let not_in_plan = json!({"isUsingOverage": true, "status": "allowed", "utilization": 0.2,
        "unifiedWindows": {"seven_day": {"utilization": 0.1, "resetsAt": at(900).timestamp()}}});
    assert_eq!(
        does(free(), billing(not_in_plan)),
        (true, billed(900), None)
    );

    // No other tool and no other line says it.
    let line = billing(json!({"isUsingOverage": true}));
    assert_eq!(Billing::of(ProviderKind::Codex, &line, at(0)), None);
    let other = json!({"type": "assistant", "message": {}});
    assert_eq!(Billing::of(ProviderKind::Claude, &other, at(0)), None);
}

#[test]
fn claude_says_how_full_the_plan_is() {
    let report = |is_enabled: bool| {
        let limits = json!([
            {"kind": "session", "group": "session", "percent": 25,
             "resets_at": "2027-01-10T14:00:00.5+00:00", "scope": null},
            {"kind": "weekly_scoped", "group": "weekly", "percent": 90,
             "resets_at": "2027-01-12T14:00:00Z", "scope": {"model": {"display_name": "Big"}}},
        ]);
        let limits = json!({"limits": limits, "extra_usage": {"is_enabled": is_enabled}});
        let lines = [
            json!({"type": "system", "subtype": "init"}),
            json!({"type": "result", "usage_report": {"rate_limits": limits}}),
        ];
        lines.map(|line| line.to_string()).join("\n")
    };
    let rows = parse_claude_usage(&report(false), at(0)).unwrap();
    // A limit for one model is not that of the account.
    assert_eq!((rows.len(), &*rows[1].window), (2, "model/Big"));
    assert_eq!(rows[0].used_fraction, Some(0.25));
    assert_eq!(
        rows[0].resets_at,
        Some(at(120) + TimeDelta::milliseconds(500))
    );
    let rows = parse_claude_usage(&report(true), at(0)).unwrap();
    assert_eq!(rows[2].window, PAID_USAGE);
    // Switched on, and nothing can be spent at the moment: that is a clear no.
    let on = r#""is_enabled":true"#;
    for (more, is_paid) in [
        (r#""disabled_reason":"out_of_credits""#, false),
        (r#""spend_limit_reached":true"#, false),
        (
            r#""disabled_reason":null,"spend_limit_reached":false"#,
            true,
        ),
        (r#""disabled_reason":"""#, true),
        // The vendor could not find out: it may be billed.
        (r#""disabled_reason":"unknown""#, true),
        (r#""disabled_reason":"fetch_error""#, true),
    ] {
        let report = report(true).replace(on, &format!("{on},{more}"));
        let rows = parse_claude_usage(&report, at(0)).unwrap();
        assert_eq!(rows.len(), if is_paid { 3 } else { 2 }, "{more}");
        let mut a = paid("claude-1", &[], -20);
        note_limits(&mut a, &rows, at(0));
        assert_eq!(a.limits.is_paid, is_paid, "{more}");
    }
    assert!(parse_claude_usage("no report\n", at(0)).is_err());

    // An answer without limits is no answer, and a real one after it counts.
    let nothing = r#"{"usage_report": {"rate_limits": null}}"#;
    assert!(parse_claude_usage(nothing, at(0)).is_err());
    let empty = r#"{"usage_report": {"rate_limits": {"limits": null}}}"#;
    assert!(parse_claude_usage(empty, at(0)).is_err());
    let both = format!("{nothing}\n{}", report(false));
    assert_eq!(parse_claude_usage(&both, at(0)).unwrap().len(), 2);
    let paid = r#"{"usage_report": {"rate_limits": {"extra_usage": {"is_enabled": true}}}}"#;
    let rows = parse_claude_usage(paid, at(0)).unwrap();
    assert_eq!(rows[0].window, PAID_USAGE);
}

// --- after a session -----------------------------------------------------------------------

fn row(window: &str, used: Option<f64>, resets_at: Option<DateTime<Utc>>) -> QuotaProbeRow {
    QuotaProbeRow {
        provider: "claude".to_string(),
        window: window.to_string(),
        used_fraction: used,
        resets_at,
        window_duration_secs: None,
        source: "test".to_string(),
        observed_at: at(0),
    }
}

#[test]
fn an_end_closes_the_account_for_the_model_that_was_named() {
    use SessionEnd::*;
    let full = [row("week", Some(1.0), Some(at(300)))];
    for (end, resets_at, seen, until) in [
        (Limit, Some(at(60)), &[][..], Some(at(60))),
        (Limit, None, &[], Some(at(10))),
        // A time that has passed would let it start again at once.
        (Limit, Some(at(-5)), &[], Some(at(10))),
        // The reading of the tool is exact, the time in its words is not.
        (Limit, Some(at(60)), &full, Some(at(300))),
        (Throttle, Some(at(60)), &[], Some(at(10))),
        (Failed, None, &full, Some(at(10))),
        (Ended, None, &[], None),
        (Silent, None, &[], None),
        (Stopped, None, &[], None),
        (Lost, None, &[], None),
        (SignedOut, None, &[], None),
    ] {
        let mut a = account("claude-1", None);
        after(&mut a, "big", end, resets_at, seen, at(0));
        assert_eq!(
            a.limits.closed.get("big").map(|c| c.until),
            until,
            "{end:?}"
        );
        assert!(!a.limits.closed.contains_key(""));
        assert_eq!(a.signed_in, end != SignedOut);
    }

    // Sessions beside each other: one that ends well, or later with less to say, opens nothing.
    let mut a = closed(account("claude-1", None), "big", at(90));
    a = closed(a, "old", at(-5));
    after(&mut a, "big", Ended, None, &[], at(0));
    after(&mut a, "big", Throttle, None, &[], at(0));
    assert_eq!(a.limits.closed.keys().collect::<Vec<_>>(), ["big"]);
    assert_eq!(a.limits.closed["big"].until, at(90));

    after(&mut a, "big", SignedOut, None, &[], at(0));
    assert!(!a.signed_in);
    // No other session makes it usable again.
    after(&mut a, "big", Ended, None, &[], at(0));
    assert!(!a.signed_in);

    // Its tool does, when it is asked after a rest. A no counts for as long again.
    assert!(!a.may_be_back(at(9)) && a.may_be_back(at(10)));
    a.note_sign_in(true, at(9));
    assert!(!a.signed_in);
    a.note_sign_in(false, at(10));
    assert!(!a.signed_in && !a.may_be_back(at(19)));
    let mut leaving = a.clone();
    leaving.removal = Some(Removal::Begun);
    leaving.note_sign_in(true, at(20));
    assert!(!leaving.signed_in, "it is being removed");
    a.note_sign_in(true, at(20));
    assert!(a.signed_in && !a.may_be_back(at(90)));
}

/// Else a model of another vendor would stay closed until the limit of Gemini starts again.
#[test]
fn in_agy_a_limit_lasts_as_long_as_the_tool_says() {
    let full = [row("week", Some(1.0), Some(at(9000)))];
    for (id, until) in [("agy-1", at(60)), ("claude-1", at(9000))] {
        let mut a = account(id, None);
        let end = SessionEnd::Limit;
        after(&mut a, "other-x", end, Some(at(60)), &full, at(0));
        assert_eq!(a.limits.closed["other-x"].until, until, "{id}");
    }
}

#[test]
fn the_used_part_is_that_of_the_fullest_window() {
    let mut a = account("claude-1", Some(0.3));
    after(&mut a, "", SessionEnd::Ended, None, &[], at(0));
    assert_eq!(a.limits.used, Some(0.3), "no reading, no change");

    let seen = [
        row("week", Some(0.5), Some(at(900))),
        row("five_hour", Some(0.9), Some(at(60))),
        row("five_hour", Some(0.2), Some(at(300))),
        row("week", Some(0.6), Some(at(900))),
        row("week", None, Some(at(900))),
        row("old", Some(1.0), Some(at(-1))),
    ];
    after(&mut a, "", SessionEnd::Ended, None, &seen, at(0));
    assert_eq!(
        (a.limits.used, a.limits.resets_at),
        (Some(0.6), Some(at(900)))
    );
}

/// What `agy usage --json` really said, with other numbers: the owner reads the same two there.
#[test]
fn every_limit_is_kept_by_its_name() {
    let bucket = |id: &str, left: f64, reset: i64| json!({"id": id, "remaining_fraction": left, "reset_time": at(reset)});
    let said = json!({"command": {"data": {"groups": [
        {"name": "Gemini Models", "buckets": [bucket("gemini-weekly", 0.7, 90), bucket("gemini-5h", 0.25, 45)]},
        {"name": "Claude and GPT models", "buckets": [bucket("3p-weekly", 0.0, 90)]},
    ]}}});
    let mut a = account("agy-1", None);
    let rows = parse_agy_usage_json(&said.to_string(), at(0)).unwrap();
    note_limits(&mut a, &rows, at(0));
    let known = |a: &Account, minutes| {
        let known = a.limits.known(at(minutes)).into_iter();
        let part = |used: f64| (used * 100.0).round() as i64;
        known
            .map(|(name, w)| (name.to_string(), part(w.used)))
            .collect::<Vec<_>>()
    };
    let is = |five: i64, week: i64| [(FIVE_HOURS.to_string(), five), (WEEK.to_string(), week)];
    assert_eq!(known(&a, 0), is(75, 30));
    // That of the other vendors' models is known, and says nothing about the account.
    let others = a.limits.of_others(at(0));
    assert_eq!(
        (others.len(), others[0].0, others[0].1.used),
        (1, WEEK, 1.0)
    );
    assert_eq!(a.limits.of_others(at(90)), []);
    assert_eq!(a.limits.fullest(at(0)).unwrap().0, FIVE_HOURS);
    // When one has begun again the other still counts, also for the choice.
    assert_eq!(known(&a, 50), is(75, 30)[1..]);
    let less = account("claude-1", Some(0.2));
    let two = [a.clone(), less];
    assert_eq!(pick(&two, &BTreeMap::new(), None, at(50)), used("claude-1"));

    // A session that heard of one limit says nothing about the other.
    let seen = [row("session", Some(0.8), Some(at(45)))];
    after(&mut a, "", SessionEnd::Ended, None, &seen, at(1));
    assert_eq!(known(&a, 1), is(80, 30));
    let seen = [row("weekly_all", Some(0.31), Some(at(90)))];
    after(&mut a, "", SessionEnd::Ended, None, &seen, at(1));
    assert_eq!(known(&a, 1), is(80, 31));
    // An hx from before reads the fullest where it always was.
    assert_eq!(a.limits.used, Some(0.8));
    assert_eq!(a.limits.resets_at, Some(at(45)));
    // The limit of one model is another one. A whole answer takes the place of all.
    note_limits(&mut a, &[row("seven_day_opus", Some(0.1), None)], at(2));
    assert_eq!(known(&a, 2), [("seven_day_opus".to_string(), 10)]);
}

/// A plan can have no 5-hour limit, whoever its vendor is. Only a whole answer says so.
#[test]
fn a_plan_without_5_hours_is_known_from_a_whole_answer() {
    let claude = |limits: serde_json::Value| {
        let report = json!({"usage_report": {"rate_limits": {"limits": limits}}});
        parse_claude_usage(&report.to_string(), at(0)).unwrap()
    };
    let codex = |limits: serde_json::Value| {
        let answer = json!({"id": 1, "result": {"rateLimits": limits}});
        parse_codex_rate_limits_response(&answer.to_string(), at(0)).unwrap()
    };
    let agy = |buckets: serde_json::Value| {
        let groups = json!([{"name": "Gemini Models", "buckets": buckets},
            {"name": "Claude and GPT models", "buckets": [{"id": "3p-5h", "remaining_fraction": 1.0}]}]);
        parse_agy_usage_json(&json!({"groups": groups}).to_string(), at(0)).unwrap()
    };
    let (soon, over) = (at(9000), at(-1));
    let week = json!({"kind": "weekly_all", "percent": 20, "resets_at": soon, "scope": null});
    let of_one = json!({"kind": "weekly_scoped", "percent": 9, "resets_at": soon,
        "scope": {"model": {"display_name": "Big"}}});
    let session = |percent: serde_json::Value, resets_at| json!({"kind": "session", "percent": percent, "resets_at": resets_at, "scope": null});
    let long = json!({"usedPercent": 20, "windowDurationMins": 10_080});
    let short = |used: serde_json::Value| json!({"usedPercent": used, "windowDurationMins": 300});
    let bucket = |id: &str, left: serde_json::Value| json!({"id": id, "remaining_fraction": left});
    for (answer, has_none) in [
        (claude(json!([week, of_one])), true),
        (claude(json!([session(json!(0), Some(soon)), week])), false),
        // So the owner of such a plan says.
        (claude(json!([session(json!(null), None), week])), true),
        // It is there: over, or without a number.
        (claude(json!([session(json!(90), Some(over)), week])), false),
        (
            claude(json!([session(json!(null), Some(soon)), week])),
            false,
        ),
        // One that hx does not know, or that has no name, could be the 5 hours.
        (
            claude(json!([week, {"kind": "five_hours", "percent": 40, "scope": null}])),
            false,
        ),
        (claude(json!([week, {"percent": 40, "scope": null}])), false),
        // Nothing is known of the plan.
        (claude(json!([of_one])), false),
        (
            claude(json!([{"kind": "seven_day_opus", "percent": 9, "scope": null}])),
            false,
        ),
        (claude(json!([])), false),
        (
            claude(json!([{"kind": "weekly_all", "percent": null, "scope": null}])),
            false,
        ),
        (codex(json!({"primary": long, "secondary": null})), true),
        (codex(json!([long])), true),
        (
            codex(json!({"primary": short(json!(5)), "secondary": long})),
            false,
        ),
        (
            codex(json!({"primary": short(json!(null)), "secondary": long})),
            false,
        ),
        // Which limit that is was a guess, and here one of two cannot be read.
        (
            codex(json!({"primary": {"usedPercent": 40}, "secondary": null})),
            false,
        ),
        (codex(json!({"primary": {}, "secondary": long})), false),
        (
            codex(json!([{"window": "primary", "usedPercent": 9}])),
            false,
        ),
        (
            codex(json!([{"name": "primary", "usedPercent": 9, "windowDurationMins": 300}])),
            false,
        ),
        (
            codex(json!([{"name": "one-model", "usedPercent": 9, "windowDurationMins": 10_080}])),
            false,
        ),
        (agy(json!([bucket("gemini-weekly", json!(0.8))])), true),
        (
            agy(json!([
                bucket("gemini-weekly", json!(0.8)),
                bucket("gemini-5h", json!(null))
            ])),
            false,
        ),
        (agy(json!([bucket("gemini-3-pro", json!(0.6))])), false),
        (agy(json!([])), false),
    ] {
        let mut a = account("claude-1", None);
        note_limits(&mut a, &answer, at(0));
        assert_eq!(a.limits.no_five_hours, has_none, "{answer:?}");
    }

    // What one session heard is a part, and an answer without any limit changes nothing.
    let mut a = account("claude-1", None);
    let end = |a: &mut Account, seen: &[QuotaProbeRow]| {
        after(a, "", SessionEnd::Ended, None, seen, at(0));
    };
    end(&mut a, &[row("week", Some(0.2), None)]);
    assert!(!a.limits.no_five_hours);
    note_limits(&mut a, &claude(json!([week])), at(0));
    note_limits(&mut a, &[], at(1));
    end(&mut a, &[row("week", Some(0.3), None)]);
    assert!(a.limits.no_five_hours);
    end(&mut a, &[row("five_hour", None, None)]);
    assert!(!a.limits.no_five_hours, "a session met it");
    // A record from before does not say it.
    let old = json!({"used": 0.2, "resets_at": null, "last_start": null, "closed": {}});
    let old: Limits = serde_json::from_value(old).unwrap();
    assert!(!old.no_five_hours);
}

/// The window and the keeper say the same number.
#[test]
fn a_little_used_is_not_nothing_and_a_little_left_neither() {
    let cases = [
        (0.0, 100),
        (0.0001, 99),
        (0.61, 39),
        (0.999, 1),
        (1.0, 0),
        (1.7, 0),
    ];
    for (used, left) in cases {
        assert_eq!(percent_left(used), left, "{used}");
    }
}

// --- how a session ended ---------------------------------------------------------------------

type End = (SessionEnd, Option<DateTime<Utc>>, Option<String>);

fn ended(vendor: ProviderKind, lines: &[serde_json::Value], stderr: &str, exit: i32) -> End {
    let clock = TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap();
    let parse = match vendor {
        ProviderKind::Claude => parse_claude_stream,
        ProviderKind::Codex => parse_codex_stream,
        ProviderKind::Agy => parse_agy_stream,
    };
    let stdout: String = lines.iter().map(|l| format!("{l}\n")).collect();
    let parsed = parse(&stdout, stderr, Some(exit), None, &clock);
    how_it_ended(&parsed, stderr, Some(exit), None)
}

fn claude_text(text: &str) -> serde_json::Value {
    json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}})
}

fn claude_limit(resets_at: DateTime<Utc>) -> serde_json::Value {
    json!({"type": "system", "subtype": "api_retry", "error": "rate_limit",
           "usage_limit": {"resets_at": resets_at.timestamp(), "rate_limit_type": "five_hour"}})
}

fn words(text: &str) -> Option<String> {
    Some(text.to_string())
}

#[test]
fn a_refused_tool_does_not_hide_a_limit() {
    let end = ended(
        ProviderKind::Claude,
        &[
            claude_text("I start."),
            claude_limit(at(120)),
            json!({"type": "result", "subtype": "success", "is_error": true,
                   "result": "You've hit your session limit · resets in 1h",
                   "permission_denials": [{"tool_name": "Bash", "reason": "no"}]}),
        ],
        "",
        0,
    );
    let said = words("You've hit your session limit · resets in 1h");
    assert_eq!(end, (SessionEnd::Limit, Some(at(120)), said));
}

#[test]
fn a_limit_that_the_session_waited_out_is_not_its_end() {
    let end = ended(
        ProviderKind::Claude,
        &[
            claude_limit(at(3)),
            claude_text("Done."),
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Done."}),
        ],
        "",
        0,
    );
    assert_eq!(end, (SessionEnd::Ended, None, None));
}

#[test]
fn each_way_a_claude_session_ends() {
    let claude = |lines: &[_], stderr: &str, exit| ended(ProviderKind::Claude, lines, stderr, exit);
    let text = claude_text("Hello.");
    let good = json!({"type": "result", "subtype": "success", "is_error": false});
    let bad = |said: &str| json!({"type": "result", "is_error": true, "result": said});

    assert_eq!(
        claude(
            &[text.clone(), bad("Login expired · Please run /login")],
            "",
            1
        ),
        (
            SessionEnd::SignedOut,
            None,
            words("Login expired · Please run /login")
        )
    );
    // The text of the tool's own message about a limit is not the model going on.
    let own = json!({"type": "assistant", "error": "rate_limit",
                     "message": {"content": [{"type": "text", "text": "Limit reached"}]}});
    assert_eq!(
        claude(&[text.clone(), own], "", 1),
        (SessionEnd::Throttle, None, words("rate_limit"))
    );
    assert_eq!(
        claude(
            &[
                text.clone(),
                bad("You've hit your weekly limit · resets in 2h")
            ],
            "",
            1
        ),
        (
            SessionEnd::Limit,
            Some(at(120)),
            words("You've hit your weekly limit · resets in 2h")
        )
    );
    assert_eq!(
        claude(&[bad("There is no model called bigg.")], "a line\n", 1),
        (
            SessionEnd::Failed,
            None,
            words("There is no model called bigg.")
        )
    );
    assert_eq!(
        claude(&[claude_text("Hello.")], "first\nlast line\n\n", 1),
        (SessionEnd::Failed, None, words("last line"))
    );
    assert_eq!(claude(&[], "", 1), (SessionEnd::Failed, None, None));
    // An exit code of 0 alone is no good end.
    assert_eq!(
        claude(&[text.clone(), bad("Broken")], "", 0),
        (SessionEnd::Failed, None, words("Broken"))
    );
    // Complaints on stderr that the session got over.
    assert_eq!(
        claude(
            &[text, good],
            "HTTP 429, trying again\nauthentication failed for a server\n",
            0
        ),
        (SessionEnd::Ended, None, None)
    );

    let parsed = Default::default();
    assert_eq!(
        how_it_ended(&parsed, "", None, Some(9)).0,
        SessionEnd::Failed
    );
    assert_eq!(
        how_it_ended(&parsed, "", Some(0), None).0,
        SessionEnd::Ended
    );
}

#[test]
fn each_way_a_codex_session_ends() {
    let codex = |lines: &[_], stderr: &str, exit| ended(ProviderKind::Codex, lines, stderr, exit);
    let text = json!({"type": "item.completed", "item": {"type": "agent_message", "text": "Hi"}});
    let done = json!({"type": "turn.completed"});
    let failed = |said: &str| json!({"type": "turn.failed", "error": {"message": said}});
    let lost = json!({"type": "error", "message": "stream lost, trying again 1/5"});

    // A lost connection that the tool got over.
    assert_eq!(
        codex(&[text.clone(), lost.clone(), text.clone(), done], "", 0),
        (SessionEnd::Ended, None, None)
    );
    assert_eq!(
        codex(&[text.clone(), lost], "", 1),
        (
            SessionEnd::Failed,
            None,
            words("stream lost, trying again 1/5")
        )
    );
    assert_eq!(
        codex(&[failed("The model 'x' is not supported.")], "", 1),
        (
            SessionEnd::Failed,
            None,
            words("The model 'x' is not supported.")
        )
    );
    let limit = "You've hit your usage limit. Try again in 2h30m.";
    assert_eq!(
        codex(&[text.clone(), failed(limit)], "", 1),
        (SessionEnd::Limit, Some(at(150)), words(limit))
    );
    // The tool renews an old token by itself: this is no lost sign-in.
    let old = "ERROR: 401 Unauthorized: Provided authentication token has expired";
    assert_eq!(
        codex(std::slice::from_ref(&text), old, 1),
        (SessionEnd::Failed, None, words(old))
    );
    let throttle = "exceeded retry limit, last status: 429 Too Many Requests";
    assert_eq!(
        codex(&[text, failed(throttle)], "", 1),
        (SessionEnd::Throttle, None, words(throttle))
    );
}

#[test]
fn each_way_an_agy_session_ends() {
    let agy = |lines: &[_], stderr: &str, exit| ended(ProviderKind::Agy, lines, stderr, exit);
    let text = json!({"type": "assistant", "text": "Hi"});
    let good = json!({"type": "result", "status": "SUCCESS"});
    let bad = |said: &str| json!({"type": "result", "status": "ERROR", "error": said});
    let limit = "Individual quota reached. Resets in 81h51m32s.";
    let reset = Some(at(81 * 60 + 51) + TimeDelta::seconds(32));

    assert_eq!(
        agy(&[text.clone(), good.clone()], "tool call denied\n", 0),
        (SessionEnd::Ended, None, None)
    );
    assert_eq!(
        agy(&[text.clone(), bad(limit)], "", 1),
        (SessionEnd::Limit, reset, words(limit))
    );
    // Said only on stderr, and with a good exit code: a used-up plan is still believed.
    assert_eq!(
        agy(&[text.clone(), good], limit, 0),
        (SessionEnd::Limit, reset, words(limit))
    );
    assert_eq!(
        agy(&[text, bad("RESOURCE_EXHAUSTED (code 429)")], "", 1),
        (
            SessionEnd::Throttle,
            None,
            words("RESOURCE_EXHAUSTED (code 429)")
        )
    );
}

fn agy_step(rest: serde_json::Value) -> serde_json::Value {
    json!({"event": "step_update", "step_update": rest})
}

fn agy_words(index: u32, state: &str, piece: &str) -> serde_json::Value {
    agy_step(
        json!({"conversation_id": "c", "step_index": index, "state": state,
                    "step_type": "agent_response", "text_delta": piece}),
    )
}

/// The stream that the tool really sends. Where the fields of its result stand was not seen.
#[test]
fn an_agy_session_as_the_tool_sends_it() {
    let clock = TestClock::new(at(0));
    let tool = |index: u32, state: &str| {
        agy_step(
            json!({"step_index": index, "state": state, "step_type": "tool",
            "tool_name": "run_command", "tool_info": {"parameters": {"CommandLine": "make"}}}),
        )
    };
    let used = |mut line: serde_json::Value| {
        line["step_update"]["usage"] = json!({"input_tokens": 100, "output_tokens": 20,
            "thinking_tokens": 15, "cache_read_tokens": 1000, "total_tokens": 120});
        line
    };
    let work = [
        json!({"event": "init", "conversation_id": "c", "init": {"model": "m"}}),
        agy_words(1, "ACTIVE", "I "),
        agy_words(1, "ACTIVE", "look."),
        used(agy_words(1, "DONE", "")),
        tool(2, "ACTIVE"),
        tool(2, "ACTIVE"),
        tool(2, "DONE"),
        tool(3, "ERROR"),
        agy_words(4, "ACTIVE", "All is "),
        used(agy_words(4, "DONE", "well.")),
    ];
    let read = |more: &[serde_json::Value]| {
        let lines = work.iter().chain(more);
        let stdout: String = lines.map(|l| format!("{l}\n")).collect();
        parse_agy_stream(&stdout, "", Some(0), None, &clock)
    };
    let texts = |parsed: &ParsedStream| -> Vec<String> {
        let texts = parsed.events.iter().filter_map(|e| match &e.kind {
            NormalEventKind::Text { text, .. } => Some(text.clone()),
            _ => None,
        });
        texts.collect()
    };

    let parsed = read(&[]);
    assert_eq!(parsed.session_id.as_deref(), Some("c"));
    assert_eq!(texts(&parsed), ["I look.", "All is well."]);
    let tools = parsed.events.iter().filter_map(|e| match &e.kind {
        NormalEventKind::Tool { ok, summary, .. } => Some((*ok, summary.as_str())),
        _ => None,
    });
    let (begun, good, bad) = (None, Some(true), Some(false));
    assert_eq!(
        tools.collect::<Vec<_>>(),
        [(begun, "make"), (good, "make"), (bad, "make")]
    );
    assert_eq!(
        parsed.effective_input_tokens(),
        2200,
        "the sum of the steps"
    );

    let fields = json!({"status": "SUCCESS", "response": "All is well.",
        "usage": {"input_tokens": 300, "output_tokens": 40, "cache_read_tokens": 2000}});
    let mut beside = fields.clone();
    beside["event"] = json!("result");
    for result in [beside, json!({"event": "result", "result": fields})] {
        let parsed = read(&[result]);
        assert_eq!(texts(&parsed), ["I look.", "All is well."]);
        assert_eq!(parsed.effective_input_tokens(), 2300);
        let (last, cumulative) = parsed.last_usage().unwrap();
        assert_eq!((last.output, cumulative), (Some(40), true));
        assert!(matches!(
            &parsed.events.last().unwrap().kind,
            NormalEventKind::End { reported: Some(status), is_error: false, .. } if status == "SUCCESS"
        ));
    }
}

#[test]
fn each_way_an_agy_session_really_ends() {
    let agy = |lines: &[_], exit| ended(ProviderKind::Agy, lines, "", exit);
    let limit = "Individual quota reached. Resets in 2h30m.";
    let bad = json!({"status": "ERROR", "error": limit, "finished_reason": "error",
                     "usage": {"input_tokens": 0, "output_tokens": 0}});
    let mut beside = bad.clone();
    beside["event"] = json!("result");
    // The words before the limit were never finished, and do not hide it.
    for result in [beside, json!({"event": "result", "result": bad})] {
        let lines = [agy_words(1, "ACTIVE", "I begin"), result];
        let end = (SessionEnd::Limit, Some(at(150)), words(limit));
        assert_eq!(agy(&lines, 1), end);
        let clock = TestClock::new(at(0));
        let stdout = format!("{}\n{}\n", lines[0], lines[1]);
        let parsed = parse_agy_stream(&stdout, "", Some(1), None, &clock);
        let NormalEventKind::Text { text, .. } = &parsed.events[0].kind else {
            panic!("{:?}", parsed.events);
        };
        assert_eq!(text, "I begin");
    }
    // Words that only the result has.
    let good = json!({"event": "result", "result": {"status": "SUCCESS", "response": "Hi"}});
    let parsed = parse_agy_stream(&good.to_string(), "", Some(0), None, &TestClock::new(at(0)));
    let NormalEventKind::Text { text, .. } = &parsed.events[0].kind else {
        panic!("{:?}", parsed.events);
    };
    assert_eq!(text, "Hi");
    assert_eq!(agy(&[good], 0), (SessionEnd::Ended, None, None));
}

// --- an account that several goals use ------------------------------------------------------------

#[test]
fn what_one_goal_notes_another_does_not_undo() {
    let root = TempDir::new().unwrap();
    let root = root.path();
    fs::create_dir(root.join("accounts")).unwrap();
    let known = serde_json::to_vec(&account("claude-1", None)).unwrap();
    fs::write(root.join("accounts/claude-1.json"), known).unwrap();
    // Each goal reads and writes by itself, all at the same time.
    std::thread::scope(|s| {
        for goal in 0..8 {
            s.spawn(move || {
                let tools = RealTools { root: root.into() };
                for n in 0..20 {
                    let model = format!("m{goal}-{n}");
                    let close = &mut |a: &mut Account| *a = closed(a.clone(), &model, at(90));
                    tools.change("claude-1", close).unwrap();
                }
            });
        }
    });
    let known = load(root).unwrap().remove(0);
    assert_eq!(known.limits.closed.len(), 8 * 20);
    let tools = RealTools { root: root.into() };
    assert!(tools.change("claude-2", &mut |_| {}).is_err());
}

// --- Codex --------------------------------------------------------------------------------------

#[test]
fn codex_drops_its_own_sandbox_only_with_full_access() {
    let mut cfg = CodexAdapterConfig::default();
    let bypass = "--dangerously-bypass-approvals-and-sandbox".to_string();
    let args = CodexAdapter::build_start_args(&cfg, "do it", "").unwrap();
    assert!(args.contains(&"workspace-write".to_string()) && !args.contains(&bypass));
    cfg.full_access = true;
    let args = CodexAdapter::build_start_args(&cfg, "do it", "").unwrap();
    assert!(!args.contains(&"--sandbox".to_string()) && args.contains(&bypass));
    assert!(args.contains(&"--skip-git-repo-check".to_string()));
}

fn hx_stub() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx-stub"))
}

fn scenario(vendor: ProviderKind, lines: &[serde_json::Value]) -> String {
    let steps: Vec<_> = lines
        .iter()
        .map(|line| json!({"stdout": line.to_string()}))
        .chain([json!({"write": {"path": "made.txt", "content": "made"}})])
        .collect();
    json!({"v": 1, "imitates": vendor, "tool_version": "1.2.3", "origin": "invented",
           "quota": [{"window": "week", "used_fraction": 0.25}], "steps": steps})
    .to_string()
}

#[test]
fn the_stub_refuses_a_request_before_the_handshake() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("scenario.json");
    fs::write(&file, scenario(ProviderKind::Codex, &[])).unwrap();
    let mut server = Command::new(hx_stub())
        .arg("--scenario")
        .arg(&file)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let read = |id| json!({"id": id, "method": "account/rateLimits/read"});
    let mut stdin = server.stdin.take().unwrap();
    for message in [
        read(1),
        json!({"id": 2, "method": "initialize", "params": {}}),
        read(3),
        json!({"method": "initialized"}),
        read(4),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let out = String::from_utf8(server.wait_with_output().unwrap().stdout).unwrap();
    let answers: Vec<serde_json::Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let refused: Vec<bool> = answers.iter().map(|a| a.get("error").is_some()).collect();
    assert_eq!(refused, [true, false, true, false], "{out}");
}

#[test]
fn the_codex_server_may_finish_what_it_does_before_it_is_stopped() {
    let tmp = TempDir::new().unwrap();
    let (tool, saved) = (tmp.path().join("codex"), tmp.path().join("saved"));
    script(
        &tool,
        &format!(
            "read -r a; echo '{{\"id\":0,\"result\":{{}}}}'; read -r b; read -r c\n\
             echo '{{\"id\":1,\"result\":{{\"usedPercent\":40}}}}'\n\
             while read -r more; do :; done; sleep 0.3; echo \"$a$b$c\" > '{}'",
            saved.display()
        ),
    );
    let adapter = CodexAdapter::new(CodexAdapterConfig {
        binary_path: tool,
        clock: Arc::new(TestClock::new(at(0))),
        ..Default::default()
    });
    assert_eq!(adapter.probe_quota().unwrap()[0].used_fraction, Some(0.4));
    let asked = fs::read_to_string(saved).expect("it was given the time to save");
    let order = [
        "\"initialize\"",
        "\"initialized\"",
        "account/rateLimits/read",
    ];
    let places = order.map(|word| asked.find(word).unwrap());
    assert!(places.is_sorted(), "{asked}");
}

#[test]
fn codex_says_that_credits_would_be_spent() {
    let tmp = TempDir::new().unwrap();
    let tool = tmp.path().join("codex");
    script(
        &tool,
        "while read -r line; do case \"$line\" in\n\
         *'\"initialize\"'*) echo '{\"id\":0,\"result\":{}}' ;;\n\
         *rateLimits*) echo '{\"id\":1,\"result\":{\"rateLimits\":{\"primary\":{\"usedPercent\":40,\"windowDurationMins\":10080},\
         \"credits\":{\"hasCredits\":true}}}}' ;;\n\
         esac; done",
    );
    let silent = tool.with_file_name("silent");
    let says = fs::read_to_string(&tool).unwrap();
    script(&silent, &says.replace("\"hasCredits\":true", ""));
    let windows = |tool: &Path, read_paid_usage| {
        let adapter = CodexAdapter::new(CodexAdapterConfig {
            binary_path: tool.to_path_buf(),
            clock: Arc::new(TestClock::new(at(0))),
            read_paid_usage,
            ..Default::default()
        });
        let rows = adapter.probe_quota().unwrap();
        rows.into_iter().map(|row| row.window).collect::<Vec<_>>()
    };
    assert_eq!(windows(&tool, false), ["week"], "the pacer of other goals");
    assert_eq!(windows(&tool, true), ["week", PAID_USAGE]);
    assert_eq!(windows(&silent, true), ["week", PAID_UNSAID]);
}

#[test]
fn a_question_to_a_tool_has_a_time_limit_whatever_it_leaves_running() {
    let start = std::time::Instant::now();
    let mut tool = Command::new("/bin/sh");
    tool.args(["-c", "sleep 20 & echo 1.2.3"]);
    let limit = std::time::Duration::from_secs(5);
    let answer = run_command_with_timeout(&mut tool, limit, limit).unwrap();
    assert_eq!(answer.stdout, b"1.2.3\n");
    assert!(start.elapsed() < limit * 2, "{:?}", start.elapsed());
}

// --- connecting, and a session of each tool -----------------------------------------------------

fn script(file: &Path, body: &str) {
    fs::write(file, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

/// One test takes a tool away for a moment: who needs that tool holds this meanwhile.
static ALL_THERE: RwLock<()> = RwLock::new(());

/// `HX_TOOL_DIR` with three scripts. They answer the version, login and status commands; anything
/// else is a session: it notes its arguments and reads a record, then plays `scenario.json` of its account.
fn tools() -> &'static Path {
    static TOOLS: OnceLock<TempDir> = OnceLock::new();
    TOOLS
        .get_or_init(|| {
            let folder = TempDir::new().unwrap();
            for (tool, own, status, answer) in [
                (
                    "claude",
                    "$CLAUDE_CONFIG_DIR",
                    "auth status --json",
                    r#"{"loggedIn": true, "email": "a@claude.example"}"#,
                ),
                (
                    "codex",
                    "$CODEX_HOME",
                    "login status",
                    "Logged in using ChatGPT",
                ),
                (
                    "agy",
                    "$HOME",
                    "login --status",
                    "Signed in as a@agy.example (Google OAuth).",
                ),
            ] {
                // Without an account variable it is the sign-in of this computer, kept beside the tool.
                let body = format!(
                    r#"own="{own}"
if test -z "$own" || test "$own" = "$OWNER_HOME"; then own="${{0%/*}}/{tool}-here"; fi
case "$*" in
  *--version*) echo "1.2.3 (stub)" ;;
  login|"login --device-auth"|"auth login") env > "$own/login"; echo "$*" > "$own/login-args"; echo yes > "$own/signed-in" ;;
  logout|"auth logout") env > "$own/../../logout"; pwd >> "$own/../../logout"
     test -f "$own/stuck" && exit 1; rm -f "$own/signed-in" ;;
  "{status}") if test -f "$own/organization"; then echo '{answer}' | sed "s/}}/, \"orgId\": \"$(cat "$own/organization")\"}}/"
     else echo '{answer}'; fi; test -f "$own/signed-in" ;;
  app-server) while read -r line; do case "$line" in
     *'"initialize"'*) hello="$line"; echo '{{"id":0,"result":{{}}}}' ;;
     *account/read*) echo '{{"id":1,"result":{{"account":{{"type":"chatgpt","email":"a@codex.example"}}}}}}'; exit ;;
     *model/list*) echo '{{"id":1,"result":{{"data":[{{"model":"gpt-9","displayName":"GPT-9","supportedReasoningEfforts":[{{"reasoningEffort":"low"}},{{"reasoningEffort":"max"}}]}},{{"model":"gone","hidden":true}}]}}}}'; exit ;;
     *rateLimits/read*) printf '%s\n' "$hello" '{{"method":"initialized"}}' "$line" | '{stub}' --scenario "$own/scenario.json" "$@"; exit ;;
     esac; done ;;
  models) printf 'gemini-9-high\tGemini 9 (High)\nclaude-x\tClaude X\n' ;;
  "-p --input-format"*) read -r line; echo '{{"type":"system"}}'
     echo '{{"type":"control_response","response":{{"response":{{"models":[{{"value":"default"}},{{"value":"big","displayName":"Big 5","supportedEffortLevels":["low","high"]}},{{"value":"old"}}]}}}}}}' ;;
  *) cat "$own/../../record" > "$own/read" 2>&1
     echo "$*" >> "$own/arguments"
     env > "$own/session"
     exec '{stub}' --scenario "$own/scenario.json" "$@" ;;
esac"#,
                    stub = hx_stub().display()
                );
                script(&folder.path().join(tool), &body);
            }
            std::env::set_var("HX_TOOL_DIR", folder.path());
            // Accounts get links to what is in the home, so that is none of a real person.
            let home = folder.path().join("home");
            fs::create_dir(&home).unwrap();
            std::env::set_var("HOME", &home);
            std::env::set_var("OWNER_HOME", &home);
            folder
        })
        .path()
}

fn sign_in(root: &Path, vendor: ProviderKind, id: Option<&str>) -> Account {
    let mut connecting = connect(root, vendor, id).unwrap();
    assert!(connecting.login.status().unwrap().success());
    connecting.finish().unwrap()
}

#[test]
fn an_account_is_connected_by_the_tools_own_login() {
    tools();
    let root = TempDir::new().unwrap();
    let root = root.path();
    assert_eq!(load(root).unwrap(), []);

    // The window was closed before the sign-in was over: nothing is connected, and the same
    // number is used again.
    let unfinished = connect(root, ProviderKind::Claude, None).unwrap();
    let said = unfinished.finish().unwrap_err().to_string();
    assert_eq!(said, "The sign-in did not finish. Enter tries again.");
    assert_eq!(load(root).unwrap(), []);

    sign_in(root, ProviderKind::Codex, None);
    let first = sign_in(root, ProviderKind::Claude, None);
    assert_eq!((first.id.as_str(), first.signed_in), ("claude-1", true));
    sign_in(root, ProviderKind::Claude, None);
    let ids: Vec<String> = load(root).unwrap().into_iter().map(|a| a.id).collect();
    assert_eq!(ids, ["claude-1", "claude-2", "codex-1"]);

    let config = fs::read_to_string(root.join("accounts/codex-1/config.toml")).unwrap();
    assert_eq!(config, "cli_auth_credentials_store = \"file\"\n");
    // The usual sign-in waits for a browser of this computer.
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let screen = ["DISPLAY", "WAYLAND_DISPLAY", "BROWSER"].map(is_set);
    let asked = match cfg!(target_os = "macos") || screen.contains(&true) {
        true => "login\n",
        false => "login --device-auth\n",
    };
    let login = fs::read_to_string(root.join("accounts/codex-1/login-args"));
    assert_eq!(login.unwrap(), asked);
    // Signed out by a session, then signed in again by the owner; a limit stays a limit.
    let tools = RealTools { root: root.into() };
    let sign_out = &mut |a: &mut Account| {
        *a = closed(a.clone(), "", at(90));
        a.signed_in = false;
    };
    let out = tools.change(&first.id, sign_out).unwrap();
    assert_eq!(tools.accounts().unwrap()[0], out);
    // What its tool says now is asked anew.
    let sign_in_file = root.join("accounts/claude-1/signed-in");
    assert!(tools.is_signed_in(&out).unwrap());
    fs::remove_file(sign_in_file).unwrap();
    assert!(!tools.is_signed_in(&out).unwrap());
    let again = sign_in(root, ProviderKind::Claude, Some("claude-1"));
    assert!(again.signed_in && again.signed_in_at > first.signed_in_at);
    assert_eq!(again.limits, out.limits);
    assert!(connect(root, ProviderKind::Codex, Some("claude-1")).is_err());
}

#[test]
fn the_sign_in_of_this_mac_is_taken_as_it_is() {
    let here = tools().join("claude-here");
    let root = TempDir::new().unwrap();
    let root = root.path();
    find_present(root).unwrap();
    assert!(
        !root.join("accounts").exists(),
        "nothing found, nothing written"
    );

    fs::create_dir(&here).unwrap();
    fs::write(here.join("signed-in"), "yes").unwrap();
    find_present(root).unwrap();
    let found = load(root).unwrap();
    let account = &found[0];
    assert_eq!((found.len(), account.id.as_str()), (1, "claude-1"));
    assert!(account.already_here && account.signed_in && !account.selected);
    let tools = RealTools { root: root.into() };
    assert_eq!(
        tools.accounts().unwrap(),
        [],
        "the owner has not selected it"
    );
    let choose = |on| select(root, "claude-1", on, true).unwrap();
    choose(true);
    assert_eq!(tools.to_stop().unwrap(), [""; 0]);
    find_present(root).unwrap();
    let all = tools.accounts().unwrap();
    assert!(all.len() == 1 && all[0].selected);
    choose(false);
    assert_eq!(tools.accounts().unwrap(), []);
    assert_eq!(tools.to_stop().unwrap(), ["claude-1"]);

    // To sign in again uses the same place: no folder of hx is named to the tool.
    let again = sign_in(root, ProviderKind::Claude, Some("claude-1"));
    assert!(again.already_here && again.selected);
    let env = fs::read_to_string(here.join("login")).unwrap();
    assert!(!env.contains("CLAUDE_CONFIG_DIR"), "{env}");
    assert!(!root.join("accounts/claude-1/login").exists());

    let own = sign_in(root, ProviderKind::Claude, None);
    assert_eq!((own.id.as_str(), own.already_here), ("claude-2", false));

    // It is the owner's, not hx's: it is never signed out.
    let before = load(root).unwrap();
    let said = remove(root, "claude-1", || false).unwrap_err().to_string();
    assert_eq!(
        said,
        "The sign-in of this computer can be turned off, not removed."
    );
    assert_eq!(load(root).unwrap(), before);
    assert!(here.join("signed-in").exists() && !here.join("../../logout").exists());

    // The window looks for it while the owner may be signing in to another one: that keeps its number.
    let root = TempDir::new().unwrap();
    let root = root.path();
    let mut under_way = connect(root, ProviderKind::Claude, None).unwrap();
    find_present(root).unwrap();
    assert!(under_way.login.status().unwrap().success());
    under_way.finish().unwrap();
    let all = load(root).unwrap();
    let all: Vec<_> = all
        .iter()
        .map(|a| (a.id.as_str(), a.already_here))
        .collect();
    assert_eq!(all, [("claude-1", false), ("claude-2", true)]);

    // The number of one that was removed is free for it too.
    let root = TempDir::new().unwrap();
    let root = root.path();
    sign_in(root, ProviderKind::Claude, None);
    remove(root, "claude-1", || false).unwrap();
    find_present(root).unwrap();
    let all = load(root).unwrap();
    assert!(all.len() == 1 && all[0].id == "claude-1" && all[0].already_here);
}

#[test]
fn an_account_is_signed_out_and_forgotten() {
    tools();
    let _there = ALL_THERE.read();
    for vendor in VENDORS {
        let root = TempDir::new().unwrap();
        let root = &root.path().canonicalize().unwrap();
        let id = sign_in(root, vendor, None).id;
        let other = sign_in(root, vendor, None).id;
        let tools = RealTools { root: root.into() };
        let who = Some(format!("{id}/big"));
        choose_keeper(root, &KeeperChoice { who, at: at(0) }).unwrap();
        // What a link in the folder leads to is not the account's.
        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("kept"), "").unwrap();
        let own = root.join("accounts").join(&id);
        std::os::unix::fs::symlink(&outside, own.join("link")).unwrap();
        // A build tool can leave folders in it that nobody may write in.
        let shut = own.join("pkg/shut");
        fs::create_dir_all(&shut).unwrap();
        fs::write(shut.join("file"), "").unwrap();
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o555)).unwrap();
        let mut late = connect(root, vendor, Some(&id)).unwrap();

        // It is out of use before anything else, and its agents end first.
        let looks = Cell::new(0);
        let is_at_work = || {
            assert_eq!(tools.to_stop().unwrap(), [id.as_str()]);
            assert!(tools.accounts().unwrap().iter().all(|a| a.id != id));
            assert!(own.join("signed-in").exists());
            looks.set(looks.get() + 1);
            looks.get() < 3
        };
        remove(root, &id, is_at_work).unwrap();
        assert!(looks.get() > 3);
        // Its own tool did it, in its own folder.
        let env = fs::read_to_string(root.join("logout")).unwrap();
        assert!(env.contains(&format!("={}\n", own.display())), "{env}");
        assert!(env.trim_end().ends_with(&own.display().to_string()));
        // What else stands in the owner's terminal could name another sign-in.
        assert!(!env.contains("OWNER_HOME"), "{env}");
        assert!(!own.exists() && outside.join("kept").exists());

        // It is nowhere, and the keeper is on any other of the vendor. The other one is as it was.
        let left = load(root).unwrap();
        assert!(left.len() == 1 && left[0].id == other && left[0].selected);
        let keeper = keeper_choice(root).unwrap().unwrap().who;
        assert_eq!(keeper, Some(format!("{vendor}/big")));
        for refused in [
            select(root, &id, true, false).is_err(),
            connect(root, vendor, Some(&id)).is_err(),
        ] {
            assert!(refused);
        }
        assert!(!own.exists());
        // A session that ended late has nothing to note, and brings nothing back.
        tools.change(&id, &mut |a| a.selected = true).unwrap();
        assert_eq!(load(root).unwrap().len(), 1);
        // An hx from before reads one that is off and signed out.
        let record = fs::read_to_string(own.with_extension("json")).unwrap();
        let record: serde_json::Value = serde_json::from_str(&record).unwrap();
        assert_eq!(
            (&record["selected"], &record["signed_in"]),
            (&json!(false), &json!(false))
        );
        // A sign-in that was open in the browser meanwhile leaves nothing behind.
        fs::create_dir(&own).unwrap();
        assert!(late.login.status().unwrap().success());
        assert!(own.join("signed-in").exists());
        let said = late.finish().unwrap_err().to_string();
        assert_eq!(said, "That account was removed.");
        assert!(!own.exists());
        assert_eq!(load(root).unwrap().len(), 1);
        // Its number is free.
        assert_eq!(sign_in(root, vendor, None).id, id);
        remove(root, &id, || false).unwrap();
        assert!(remove(root, "claude-9", || false).is_err());
        assert!(remove(root, "../outside", || false).is_err());
        assert!(outside.join("kept").exists());
    }
}

/// The lowest number without an account is taken, and the others keep theirs.
#[test]
fn a_new_account_gets_the_lowest_number_that_is_free() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let root = root.path();
    let vendor = ProviderKind::Claude;
    let ids = || {
        let all = load(root).unwrap().into_iter();
        all.map(|a| a.id).collect::<Vec<_>>()
    };
    let is_there = |id: &str| root.join("accounts").join(id).exists();
    let new = || connect(root, vendor, None).unwrap();
    let finish = |mut under_way: Connecting| {
        assert!(under_way.login.status().unwrap().success());
        under_way.finish()
    };
    for _ in 0..3 {
        sign_in(root, vendor, None);
    }
    let tools = RealTools { root: root.into() };
    let used = &mut |a: &mut Account| *a = closed(a.clone(), "", at(90));
    tools.change("claude-1", used).unwrap();
    rename(root, "claude-1", "work").unwrap();
    remove(root, "claude-1", || false).unwrap();
    assert_eq!(ids(), ["claude-2", "claude-3"]);

    // A sign-in that is broken off leaves the number as free as it was.
    let said = new().finish().unwrap_err().to_string();
    assert_eq!(said, "The sign-in did not finish. Enter tries again.");
    assert!(!is_there("claude-1"));
    // Two windows at the same moment: each has a number of its own.
    let (one, two) = (new(), new());
    assert_eq!(finish(two).unwrap().id, "claude-4");
    // Nothing of the one before is left on it.
    let one = finish(one).unwrap();
    assert_eq!((one.id.as_str(), &one.name), ("claude-1", &None));
    assert_eq!(one.limits, Limits::default());
    assert!(one.selected && !one.stop && one.removal.is_none());
    assert_eq!(ids(), ["claude-1", "claude-2", "claude-3", "claude-4"]);

    // One that is only being removed has its number still.
    let stuck = root.join("accounts/claude-2/stuck");
    fs::write(&stuck, "").unwrap();
    assert!(remove(root, "claude-2", || false).is_err());
    assert_eq!(sign_in(root, vendor, None).id, "claude-5");
    fs::remove_file(&stuck).unwrap();
    // So has one where the owner signs in again meanwhile, until that is over.
    let late = connect(root, vendor, Some("claude-3")).unwrap();
    assert!(connect(root, vendor, Some("claude-3")).is_err());
    remove(root, "claude-2", || false).unwrap();
    remove(root, "claude-3", || false).unwrap();
    assert_eq!(sign_in(root, vendor, None).id, "claude-2");
    assert_eq!(sign_in(root, vendor, None).id, "claude-6");
    fs::create_dir(root.join("accounts/claude-3")).unwrap();
    assert!(finish(late).is_err());
    assert!(!is_there("claude-3"));

    // The window was killed during a sign-in that came to its end: nobody is signed in there when the
    // number is used again.
    let mut killed = new();
    assert!(killed.login.status().unwrap().success());
    drop(killed);
    assert!(is_there("claude-3/signed-in"));
    let next = new();
    assert!(!is_there("claude-3/signed-in"));
    assert!(next.finish().is_err());
    // The slower one of two windows that remove an account finds no other one there.
    let looks = Cell::new(0);
    let is_at_work = || {
        looks.set(looks.get() + 1);
        if looks.get() == 1 {
            remove(root, "claude-1", || false).unwrap();
            assert_eq!(sign_in(root, vendor, None).id, "claude-3");
        }
        false
    };
    remove(root, "claude-1", is_at_work).unwrap();
    assert_eq!(sign_in(root, vendor, None).id, "claude-1");
}

/// What was asked or begun before the owner signed in is about whoever had the number then.
#[test]
fn what_is_late_says_nothing_about_the_next_account_with_that_number() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let real = RealTools {
        root: root.path().into(),
    };
    let before = sign_in(root.path(), ProviderKind::Claude, None);
    let now = sign_in(root.path(), ProviderKind::Claude, Some("claude-1"));
    let full = [row("five_hour", Some(1.0), Some(at(90)))];
    // However the time of the sign-in and that of the question stand to each other.
    let note = &mut |a: &mut Account| {
        note_limits(a, &full, at(0));
        after(a, "", SessionEnd::SignedOut, None, &full, at(0));
    };
    assert_eq!(real.change_of(&before, note).unwrap(), now);
    let now = real.change_of(&now, note).unwrap();
    assert!(!now.signed_in && now.limits.used == Some(1.0));
}

#[test]
fn a_name_comes_back_with_the_account() {
    tools();
    let _there = ALL_THERE.read();
    for vendor in VENDORS {
        let root = TempDir::new().unwrap();
        let root = root.path();
        let names = || fs::read_to_string(root.join("names.json")).unwrap_or_default();
        let name = |a: &Account| {
            let all = load(root).unwrap();
            all.iter().find(|b| b.id == a.id).unwrap().full_name()
        };
        // As the window does it once the tool has said whose it is.
        let asks = |a: &Account, is_new| {
            let who = whose(root, a).unwrap().unwrap();
            remember_name(root, a, &who, is_new).unwrap();
        };
        let shown = |own: &str| Some(format!("{} {own}", hx_adapters::accounts::shown(vendor)));

        // One that never had a name is not remembered.
        let first = sign_in(root, vendor, None);
        asks(&first, true);
        assert_eq!((name(&first), names()), (None, String::new()));
        rename(root, &first.id, "work").unwrap();
        assert_eq!(name(&first), shown("work"));
        asks(&first, false);
        // No address stands there, nor its plain hash.
        assert!(names().contains("work") && !names().contains("example"));
        let plain = hx_core::sha256_hex(format!("a@{vendor}.example").as_bytes());
        assert!(!names().contains(&plain));
        // An hx from before drops it when it notes something.
        let tools = RealTools { root: root.into() };
        tools.change(&first.id, &mut |a| a.name = None).unwrap();
        asks(&first, false);
        assert_eq!(name(&first), shown("work"));
        // To sign in again keeps it.
        let first = sign_in(root, vendor, Some(&first.id));
        assert_eq!(name(&first), shown("work"));

        // It comes back, whichever number the account has then, and not before the tool has answered.
        let other = sign_in(root, vendor, None);
        remove(root, &first.id, || false).unwrap();
        remove(root, &other.id, || false).unwrap();
        let taken = connect(root, vendor, None).unwrap();
        let again = sign_in(root, vendor, None);
        drop(taken);
        assert_eq!((again.id.as_str(), name(&again)), (&*other.id, None));
        // Nor to one that is there without a name since long.
        asks(&again, false);
        assert_eq!(name(&again), None);
        asks(&again, true);
        assert_eq!(name(&again), shown("work"));

        // What was asked about the one before says nothing, and neither does another plan.
        let next = sign_in(root, vendor, Some(&again.id));
        rename(root, &next.id, "home").unwrap();
        let before = names();
        asks(&again, false);
        assert_eq!(names(), before);
        asks(&next, false);
        assert!(names().contains("home") && !names().contains("work"));

        // One that was taken away is forgotten.
        rename(root, &next.id, "").unwrap();
        assert_eq!(name(&next), None);
        asks(&next, false);
        assert!(!names().contains("home"));
        remove(root, &next.id, || false).unwrap();
        let last = sign_in(root, vendor, None);
        asks(&last, true);
        assert_eq!(name(&last), None);
    }
}

/// The tool of `codex` names no organization: here all its accounts look the same.
fn names_its_owner(root: &Path, id: &str, is_new: bool) -> Option<String> {
    let find = || load(root).unwrap().into_iter().find(|a| a.id == id);
    let account = find().unwrap();
    let who = whose(root, &account).unwrap().unwrap();
    remember_name(root, &account, &who, is_new).unwrap();
    find().unwrap().name
}

/// The number and the name that the next account gets.
fn connects(root: &Path) -> (String, Option<String>) {
    let id = sign_in(root, ProviderKind::Codex, None).id;
    let name = names_its_owner(root, &id, true);
    (id, name)
}

#[test]
fn two_accounts_that_look_the_same_keep_their_own_names() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let root = root.path();
    assert_eq!(connects(root), ("codex-1".to_string(), None));
    rename(root, "codex-1", "home").unwrap();
    names_its_owner(root, "codex-1", false);
    // The name of one that is there is not given to another one.
    assert_eq!(connects(root), ("codex-2".to_string(), None));
    rename(root, "codex-2", "work").unwrap();
    for id in ["codex-2", "codex-1"] {
        names_its_owner(root, id, false);
    }
    remove(root, "codex-2", || false).unwrap();
    names_its_owner(root, "codex-1", false);
    let work = Some("work".to_string());
    assert_eq!(connects(root), ("codex-2".to_string(), work));
}

/// The tool may not say whose it is any more before the account is removed.
#[test]
fn a_name_that_was_changed_or_taken_away_does_not_come_back() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let root = root.path();
    connects(root);
    rename(root, "codex-1", "work").unwrap();
    names_its_owner(root, "codex-1", false);
    for (name, back) in [("home", Some("home".to_string())), ("", None)] {
        rename(root, "codex-1", name).unwrap();
        remove(root, "codex-1", || false).unwrap();
        assert_eq!(connects(root), ("codex-1".to_string(), back));
    }
    // What is remembered of the one that had the number before stays as it is.
    rename(root, "codex-1", "work").unwrap();
    names_its_owner(root, "codex-1", false);
    remove(root, "codex-1", || false).unwrap();
    sign_in(root, ProviderKind::Codex, None);
    rename(root, "codex-1", "other").unwrap();
    let names = fs::read_to_string(root.join("names.json")).unwrap();
    assert!(names.contains("work") && !names.contains("other"));
}

#[test]
fn names_that_cannot_be_read_are_begun_anew() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let root = root.path();
    connects(root);
    rename(root, "codex-1", "work").unwrap();
    for broken in ["", r#"{"names":[]}"#] {
        fs::write(root.join("names.json"), broken).unwrap();
        names_its_owner(root, "codex-1", false);
        let names = fs::read_to_string(root.join("names.json")).unwrap();
        assert!(names.contains("work"));
    }
}

/// One address can have a plan of its own and one of a company.
#[test]
fn an_account_of_a_company_has_a_name_of_its_own() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let root = root.path();
    let vendor = ProviderKind::Claude;
    let signs_in = |organization: &str| {
        let a = sign_in(root, vendor, None);
        let own = root.join("accounts").join(&a.id);
        fs::write(own.join("organization"), organization).unwrap();
        a
    };
    let asks = |a: &Account| {
        let who = whose(root, a).unwrap().unwrap();
        assert_eq!(who.address, "a@claude.example");
        remember_name(root, a, &who, true).unwrap();
        let all = load(root).unwrap();
        all.iter().find(|b| b.id == a.id).unwrap().full_name()
    };
    let work = signs_in("o-1");
    rename(root, &work.id, "work").unwrap();
    asks(&work);
    remove(root, &work.id, || false).unwrap();
    let own = signs_in("o-2");
    assert_eq!(asks(&own), None);
    assert_eq!(asks(&signs_in("o-1")).as_deref(), Some("Claude work"));
}

/// The usual folders of a tool and of an account, below the home and below the folder of the account;
/// then what is shared, and what never is.
type Setup = (
    ProviderKind,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

const SETUPS: [Setup; 3] = [
    (
        ProviderKind::Claude,
        ".claude",
        &[
            "CLAUDE.md",
            "skills/paint/SKILL.md",
            "agents/reader.md",
            "commands/tidy.md",
            "rules/words.md",
            "output-styles/short.md",
        ],
        &[
            "settings.json",
            ".claude.json",
            ".credentials.json",
            "history.jsonl",
            "plugins/one/plugin.json",
            "projects/p/s.jsonl",
            "skills/synced/theirs/SKILL.md",
            "skills/.trash/old/SKILL.md",
        ],
    ),
    (
        ProviderKind::Codex,
        ".codex",
        &[
            "AGENTS.md",
            "AGENTS.override.md",
            "skills/paint/SKILL.md",
            "prompts/tidy.md",
        ],
        &[
            "auth.json",
            "history.jsonl",
            "sessions/s.jsonl",
            "skills/.system/one/SKILL.md",
        ],
    ),
    (
        ProviderKind::Agy,
        "",
        &[
            ".gemini/AGENTS.md",
            ".gemini/GEMINI.md",
            ".gemini/config/AGENTS.md",
            ".gemini/config/GEMINI.md",
            ".agents/skills/paint/SKILL.md",
            ".gemini/skills/draw/SKILL.md",
            ".gemini/antigravity-cli/skills/cut/SKILL.md",
            ".gemini/config/skills/fold/SKILL.md",
            ".gemini/config/rules/words.md",
            ".gemini/config/agents/reader.md",
        ],
        &[
            ".gemini/settings.json",
            ".gemini/oauth_creds.json",
            ".gemini/config/mcp_config.json",
            ".gemini/config/hooks.json",
            ".gemini/config/plugins/one/plugin.json",
            ".gemini/antigravity-cli/settings.json",
        ],
    ),
];

fn write(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn is_there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

#[test]
fn every_account_has_the_owners_instructions_and_skills_and_no_more() {
    tools();
    let _there = ALL_THERE.read();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let root = TempDir::new().unwrap();
    let root = &root.path().canonicalize().unwrap();
    let real = RealTools { root: root.into() };
    for (vendor, usual, shared, never) in SETUPS {
        let theirs = home.join(usual);
        for file in shared.iter().chain(never) {
            write(&theirs.join(file), "the owner's");
        }
        let account = sign_in(root, vendor, None);
        let own = root.join("accounts").join(&account.id);
        let reads = |file: &str| fs::read_to_string(own.join(file)).ok();
        // Two goals start a session at the same time.
        let start = || real.adapter(&account, None).map(|_| ()).unwrap();
        std::thread::scope(|both| {
            both.spawn(start);
            both.spawn(start);
        });
        for file in shared {
            assert_eq!(reads(file).as_deref(), Some("the owner's"), "{file}");
        }
        for file in never {
            assert!(!is_there(&own.join(file)), "{file}");
        }

        // A link follows each change. What the owner deletes goes, and what they add comes.
        let (first, skill) = (shared[0], shared.iter().find(|f| f.contains("skills/")));
        let skill = Path::new(skill.unwrap()).parent().unwrap();
        let skills = skill.parent().unwrap();
        write(&theirs.join(first), "new words");
        assert_eq!(reads(first).as_deref(), Some("new words"));
        // Many keep these things in a repository, and have only links in the usual folder.
        let kept = home.join(format!("kept-{vendor}"));
        fs::create_dir(&kept).unwrap();
        for (path, name) in [(Path::new(first), "words"), (skills, "skills")] {
            fs::rename(theirs.join(path), kept.join(name)).unwrap();
            std::os::unix::fs::symlink(kept.join(name), theirs.join(path)).unwrap();
        }
        write(&kept.join("skills/hum/SKILL.md"), "hm");
        start();
        assert_eq!(reads(first).as_deref(), Some("new words"));
        assert!(own.join(skills).join("hum/SKILL.md").exists());
        fs::remove_file(theirs.join(first)).unwrap();
        fs::remove_dir_all(theirs.join(skill)).unwrap();
        write(&theirs.join(skills).join("sing/SKILL.md"), "la");
        start();
        assert!(!is_there(&own.join(first)) && !is_there(&own.join(skill)));
        assert!(own.join(skills).join("sing/SKILL.md").exists());

        // What is there and was not made here stays, whatever it is.
        write(&own.join(first), "the account's");
        write(&own.join(skill).join("SKILL.md"), "the account's");
        let elsewhere = own.join(skills).join("elsewhere");
        std::os::unix::fs::symlink("/nowhere", &elsewhere).unwrap();
        write(&theirs.join(first), "the owner's");
        write(&theirs.join(skill).join("SKILL.md"), "the owner's");
        write(&theirs.join(skills).join("elsewhere/SKILL.md"), "");
        start();
        assert_eq!(reads(first).as_deref(), Some("the account's"));
        let kept = fs::read_to_string(own.join(skill).join("SKILL.md"));
        assert_eq!(kept.unwrap(), "the account's");
        assert_eq!(fs::read_link(&elsewhere).unwrap(), Path::new("/nowhere"));

        // Removing the account deletes its links, and nothing of the owner's.
        remove(root, &account.id, || false).unwrap();
        assert!(!own.exists());
        assert!(theirs.join(skills).join("sing/SKILL.md").exists());
        for file in shared.iter().chain(never) {
            assert!(theirs.join(file).exists(), "{file}");
        }
    }
}

#[test]
fn a_session_starts_also_when_nothing_can_be_linked() {
    tools();
    let _there = ALL_THERE.read();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    write(&home.join(".codex/prompts/one.md"), "the owner's");
    let root = TempDir::new().unwrap();
    let root = &root.path().canonicalize().unwrap();
    let real = RealTools { root: root.into() };
    let account = sign_in(root, ProviderKind::Codex, None);
    let own = root.join("accounts").join(&account.id);
    // A file stands where a folder would be, and another folder leads out of the account.
    fs::write(own.join("prompts"), "").unwrap();
    let outside = root.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, own.join("skills")).unwrap();
    write(&home.join(".codex/skills/hum/SKILL.md"), "la");
    assert!(real.adapter(&account, None).is_ok());
    assert!(own.join("prompts").is_file());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

    // The same further down: not even an empty folder is made out there.
    write(&home.join(".gemini/config/rules/hum.md"), "la");
    let deep = sign_in(root, ProviderKind::Agy, None);
    let link = root.join("accounts").join(&deep.id).join(".gemini");
    std::os::unix::fs::symlink(&outside, link).unwrap();
    assert!(real.adapter(&deep, None).is_ok());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

    // The sign-in of this computer has it all already.
    let present = Account {
        already_here: true,
        ..account
    };
    fs::remove_file(own.join("prompts")).unwrap();
    assert!(real.adapter(&present, None).is_ok());
    assert!(!is_there(&own.join("prompts")));
}

#[test]
fn an_account_that_cannot_be_signed_out_is_not_used_and_can_be_removed_later() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let root = root.path();
    for vendor in VENDORS {
        let id = sign_in(root, vendor, None).id;
        let own = root.join("accounts").join(&id);
        fs::write(own.join("stuck"), "").unwrap();
        let said = remove(root, &id, || false).unwrap_err().to_string();
        assert_eq!(said, "Its tool could not sign it out.");
        let all = load(root).unwrap();
        let kept = all.iter().find(|a| a.id == id).unwrap();
        assert!(!kept.selected && !kept.signed_in && kept.stop && own.exists());
        assert!(select(root, &id, true, false).is_err());
        assert!(connect(root, vendor, Some(&id)).is_err());

        fs::remove_file(own.join("stuck")).unwrap();
        remove(root, &id, || false).unwrap();
        assert!(!own.exists() && load(root).unwrap().is_empty());
    }
}

/// An account of an earlier hx was in use, and stays so.
#[test]
fn an_account_of_an_earlier_hx_stays_in_use() {
    let root = TempDir::new().unwrap();
    let root = root.path();
    fs::create_dir(root.join("accounts")).unwrap();
    let old = json!({"id": "claude-1", "vendor": "claude", "signed_in": true,
        "limits": {"used": 0.5, "resets_at": null, "last_start": null, "closed": {}}});
    fs::write(root.join("accounts/claude-1.json"), old.to_string()).unwrap();
    let tools = RealTools { root: root.into() };
    assert_eq!(tools.accounts().unwrap(), [account("claude-1", Some(0.5))]);
    assert_eq!(tools.to_stop().unwrap(), [""; 0]);
}

/// A tool that does not take an effort may well work without it.
#[test]
fn a_failure_with_an_effort_closes_only_that() {
    let resting = closed(account("claude-1", None), "@high", at(10));
    let all = [resting];
    let none = BTreeMap::new();
    let pick = |want: Option<Want>| pick(&all, &none, want.as_ref(), at(0));
    let use_it = Pick::Use("claude-1".to_string());
    assert_eq!(pick(None), use_it);
    assert_eq!(pick(want("claude@low")), use_it);
    assert!(matches!(
        pick(want("claude@high")),
        Pick::Wait { until: Some(until), .. } if until == at(10)
    ));
}

#[test]
fn who_is_wanted_is_read_and_written_the_same() {
    for words in [
        "claude",
        "claude-2",
        "codex/big",
        "codex@high",
        "agy-1/a.b-c@x",
    ] {
        assert_eq!(Want::read(words).unwrap().words(), words);
    }
    for odd in [
        "claude@",
        "claude/@high",
        "@high",
        "claude@very high",
        "other@high",
    ] {
        assert_eq!(Want::read(odd), None, "{odd}");
    }
}

#[test]
fn a_tool_says_which_models_it_has() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let root = root.path();
    let read = |vendor| {
        let account = sign_in(root, vendor, None);
        let all = models(root, &account).unwrap().into_iter();
        all.map(|m| (m.name, m.shown, m.efforts.join(" ")))
            .collect::<Vec<_>>()
    };
    let model = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    // What stands for none is not one of them.
    assert_eq!(
        read(ProviderKind::Claude),
        [model("big", "Big 5", "low high"), model("old", "old", "")]
    );
    assert_eq!(
        read(ProviderKind::Codex),
        [model("gpt-9", "GPT-9", "low max")]
    );
    // Also those of another vendor.
    assert_eq!(
        read(ProviderKind::Agy),
        [
            model("gemini-9-high", "Gemini 9 (High)", ""),
            model("claude-x", "Claude X", "")
        ]
    );
}

/// The window shows whose it is to the owner, and nothing of that is on record. What is used is.
#[test]
fn a_tool_says_whose_account_it_is() {
    tools();
    let _there = ALL_THERE.read();
    let root = TempDir::new().unwrap();
    let root = root.path();
    for vendor in VENDORS {
        let account = sign_in(root, vendor, None);
        let expected = format!("a@{vendor}.example");
        let said = whose(root, &account).unwrap();
        assert_eq!(said.map(|who| who.address), Some(expected));
        // It is not selected, and asked all the same.
        select(root, &account.id, false, true).unwrap();
        let own = root.join("accounts").join(&account.id);
        fs::write(own.join("scenario.json"), scenario(vendor, &[])).unwrap();
        read_limits(root, &account).unwrap();
        let record = root.join(format!("accounts/{}.json", account.id));
        let limits = load(root).unwrap().into_iter().find(|a| a.id == account.id);
        let limits = limits.unwrap().limits;
        assert_eq!(limits.used, Some(0.25), "{vendor}");
        assert!(limits.read_at.is_some() && limits.last_start.is_none());
        assert!(!fs::read_to_string(record).unwrap().contains("example"));
    }
}

#[test]
fn a_session_of_each_tool_has_full_access() {
    use hx_adapters::LegStartSpec;
    use std::time::{Duration, Instant};

    let tool_dir = tools();
    let tmp = TempDir::new().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let root = top.join("root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("record"), "secret").unwrap();
    let real = RealTools { root: root.clone() };

    // An API key would be billed, so no login gets one, and no session starts next to one.
    std::env::set_var("SOME_API_KEY", "x");
    sign_in(&root, ProviderKind::Claude, None);
    let env = fs::read_to_string(root.join("accounts/claude-1/login")).unwrap();
    assert!(!env.contains("API_KEY"), "{env}");
    for (name, _) in std::env::vars().filter(|(name, _)| is_forbidden_api_key_var(name)) {
        std::env::remove_var(name);
    }

    for (vendor, lines) in [
        (
            ProviderKind::Claude,
            vec![
                json!({"type": "rate_limit_event", "rate_limit_info":
                    {"status": "allowed", "utilization": 0.25, "rateLimitType": "five_hour"}}),
                claude_text("Made."),
                json!({"type": "result", "subtype": "success", "is_error": false}),
            ],
        ),
        (
            ProviderKind::Codex,
            vec![
                json!({"type": "item.completed", "item": {"type": "agent_message", "text": "Made."}}),
                json!({"type": "turn.completed"}),
            ],
        ),
        (
            ProviderKind::Agy,
            vec![
                json!({"type": "assistant", "text": "Made."}),
                json!({"type": "result", "status": "SUCCESS"}),
            ],
        ),
    ] {
        let id = format!("{vendor}-1");
        let account = sign_in(&root, vendor, Some(&id));
        let own = root.join("accounts").join(&account.id);
        fs::write(own.join("scenario.json"), scenario(vendor, &lines)).unwrap();
        let session = root.join("goals/shop/1/sessions").join(&account.id);
        let folder = root.join("work/shop/1").join(&account.id);
        fs::create_dir_all(&session).unwrap();
        fs::create_dir_all(&folder).unwrap();
        fs::write(session.join("prompt.md"), "Make it.").unwrap();

        let adapter = real.adapter(&account, Some("high")).unwrap();
        let mut handle = adapter
            .start(&LegStartSpec {
                leg: "w1".to_string(),
                model: String::new(),
                clone: folder.clone(),
                brief: session.join("prompt.md"),
                raw_dir: session.join("raw"),
            })
            .unwrap();
        let start = Instant::now();
        while !adapter.try_wait(&mut handle).unwrap() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(10));
        }

        // One byte that is no text must not hide what the session said.
        fs::write(&handle.raw_stderr, b"caf\xe9\n").unwrap();
        let mut seen = adapter.events(&handle).unwrap();
        let end = how_it_ended(&seen, "", handle.exit_code, handle.signal);
        assert_eq!(end, (SessionEnd::Ended, None, None), "{vendor}: {seen:?}");
        assert_eq!(handle.tool_version, "1.2.3");
        assert_eq!(fs::read_to_string(folder.join("made.txt")).unwrap(), "made");
        assert_eq!(fs::read_to_string(own.join("read")).unwrap(), "secret");
        let arguments = fs::read_to_string(own.join("arguments")).unwrap();
        let full_access = match vendor {
            ProviderKind::Claude => "--permission-mode bypassPermissions",
            ProviderKind::Codex => "--dangerously-bypass-approvals-and-sandbox",
            ProviderKind::Agy => "--dangerously-skip-permissions",
        };
        let effort = match vendor {
            ProviderKind::Codex => "-c model_reasoning_effort=\"high\"",
            _ => "--effort high",
        };
        assert!(arguments.contains(effort), "{vendor}: {arguments}");
        assert!(arguments.contains(full_access), "{vendor}: {arguments}");

        seen.quota_samples.extend(adapter.probe_quota().unwrap());
        let note = &mut |a: &mut Account| {
            after(a, "", end.0, end.1, &seen.quota_samples, Utc::now());
        };
        let account = real.change(&account.id, note).unwrap();
        assert_eq!(account.limits.used, Some(0.25), "{vendor}");

        let env = fs::read_to_string(own.join("session")).unwrap();
        let home = std::env::var("HOME").unwrap();
        let real_home = env.lines().any(|line| line == format!("HOME={home}"));
        assert_eq!(real_home, vendor != ProviderKind::Agy);
        assert!(env.contains(&own.display().to_string()));
    }
    let ids: Vec<String> = load(&root).unwrap().into_iter().map(|a| a.id).collect();
    assert_eq!(ids, ["claude-1", "codex-1", "agy-1"]);

    let alone = ALL_THERE.write().unwrap();
    fs::rename(tool_dir.join("agy"), tool_dir.join("away")).unwrap();
    let missing = connect(&root, ProviderKind::Agy, None);
    fs::rename(tool_dir.join("away"), tool_dir.join("agy")).unwrap();
    drop(alone);
    assert_eq!(
        missing.err().unwrap().to_string(),
        "Antigravity's tool is not installed. Install it, then try again."
    );
}
