//! `./ask` as a session sees it (`docs/spec/12-strategist-and-owner-loop.md` §15.3). What hx answers
//! is in `keeper_loop.rs`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use hx_bench::ask::{parse, Ask, Reply, Request};
use tempfile::TempDir;

fn words(line: &[&str]) -> Vec<String> {
    line.iter().map(|w| w.to_string()).collect()
}

fn some(text: &str) -> Option<String> {
    Some(text.to_string())
}

#[test]
fn every_verb_is_read() {
    let task = |from, model| Ask::Task {
        text: "Write it.".into(),
        from,
        model,
        no_instrument: false,
    };
    let say = |text: &str| Ask::Say { text: text.into() };
    let instrument = |text: &str, drop| Ask::Instrument {
        text: text.into(),
        drop,
    };
    let cases: [(&[&str], Ask); 25] = [
        (&["look"], Ask::Look { id: None }),
        (&["look", "t5.1"], Ask::Look { id: some("t5.1") }),
        (&["task", "Write it."], task(None, None)),
        (
            &["task", "Write it.", "--from", "t3.2", "--model", "claude/x"],
            task(some("t3.2"), some("claude/x")),
        ),
        (
            &["task", "--from", "t0", "Write it."],
            task(some("t0"), None),
        ),
        (
            &["stop", "t5", "wrong way"],
            Ask::Stop {
                id: "t5".into(),
                why: "wrong way".into(),
            },
        ),
        (
            &["task", "--no-instrument", "Write it."],
            Ask::Task {
                text: "Write it.".into(),
                from: None,
                model: None,
                no_instrument: true,
            },
        ),
        (&["instrument", "Counts."], instrument("Counts.", false)),
        (
            &["instrument", "--drop", "It is wrong."],
            instrument("It is wrong.", true),
        ),
        (&["page"], Ask::Page { drop: false }),
        (&["page", "--drop"], Ask::Page { drop: true }),
        (
            &["give", "t5.1", "It works."],
            Ask::Give {
                id: "t5.1".into(),
                text: "It works.".into(),
            },
        ),
        (&["measure"], Ask::Measure { id: None }),
        (&["measure", "t5"], Ask::Measure { id: some("t5") }),
        (&["say", "It works."], say("It works.")),
        (&["say", "-- and more\nlines"], say("-- and more\nlines")),
        (&["wait", "30m"], Ask::Wait { minutes: 30 }),
        (&["wait", "12h"], Ask::Wait { minutes: 720 }),
        (&["wait", "3d"], Ask::Wait { minutes: 4320 }),
        (
            &["keeper", "claude-2/x"],
            Ask::Keeper {
                who: "claude-2/x".into(),
            },
        ),
        // A version is also named by its tag, as `project/` has it.
        (&["look", "hx/t5.1"], Ask::Look { id: some("t5.1") }),
        (&["measure", "hx/t0"], Ask::Measure { id: some("t0") }),
        (
            &["task", "Write it.", "--from", "hx/t0"],
            task(some("t0"), None),
        ),
        (
            &["stop", "hx/t5.1", "hx/t5.1 is wrong"],
            Ask::Stop {
                id: "t5.1".into(),
                why: "hx/t5.1 is wrong".into(),
            },
        ),
        (
            &["give", "hx/t5.1", "It works."],
            Ask::Give {
                id: "t5.1".into(),
                text: "It works.".into(),
            },
        ),
    ];
    for (line, ask) in cases {
        assert_eq!(parse(&words(line)), Ok(ask), "{line:?}");
    }
}

#[test]
fn a_wrong_line_is_answered_with_the_usage_of_its_verb() {
    let cases: [(&[&str], &str); 21] = [
        (&["task"], "ask task "),
        (&["task", "  "], "ask task "),
        (&["task", "a", "b"], "ask task "),
        (&["task", "a", "--from"], "ask task "),
        (&["task", "a", "--fast"], "ask task "),
        (&["task", "a", "--done", "3"], "ask task "),
        (&["stop", "t5"], "ask stop "),
        (&["instrument"], "ask instrument "),
        (&["instrument", "--drop"], "ask instrument "),
        (&["instrument", "--done", "6", "Six."], "ask instrument "),
        (&["page", "now"], "ask page"),
        (&["give", "t5"], "ask give "),
        (&["say", "a", "--result", "t5"], "ask say "),
        (&["measure", "a", "b"], "ask measure "),
        (&["say"], "ask say "),
        (&["keeper"], "ask keeper "),
        (&["wait"], "say a time such as 30m, 12h or 3d"),
        (&["wait", "tomorrow"], "say a time such as 30m, 12h or 3d"),
        (&["wait", "0m"], "say a time such as 30m, 12h or 3d"),
        (
            &["wait", "99999999999999999999d"],
            "say a time such as 30m, 12h or 3d",
        ),
        (&["wait", "é"], "say a time such as 30m, 12h or 3d"),
    ];
    for (line, usage) in cases {
        let said = parse(&words(line)).unwrap_err();
        assert!(said.starts_with(usage), "{line:?}: {said}");
        assert_eq!(said.lines().count(), 1, "{line:?}: {said}");
    }
    for line in [&[][..], &["finish"][..]] {
        assert_eq!(parse(&words(line)).unwrap_err().lines().count(), 10);
    }
}

/// Runs the program of a session, and answers its request as the supervisor would.
fn ask(folder: &Path, line: &[&str], ok: bool, answer: &str) -> (Request, Output) {
    let program = env!("CARGO_BIN_EXE_hx-ask-goal");
    let child = Command::new(program)
        .arg(folder)
        .args(line)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let outbox = folder.join("outbox");
    let request = loop {
        let files = fs::read_dir(&outbox).into_iter().flatten().flatten();
        let mut names = files.map(|f| f.file_name().into_string().unwrap());
        if let Some(name) = names.find(|n| !n.starts_with('.')) {
            let raw = fs::read(outbox.join(&name)).unwrap();
            let request: Request = serde_json::from_slice(&raw).unwrap();
            assert_eq!(name, format!("{}.json", request.id));
            fs::remove_file(outbox.join(&name)).unwrap();
            break request;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let reply = Reply {
        id: request.id.clone(),
        ok,
        text: answer.to_string(),
    };
    fs::create_dir_all(folder.join("inbox")).unwrap();
    let place = folder.join("inbox").join(format!("{}.json", request.id));
    fs::write(place, serde_json::to_vec(&reply).unwrap()).unwrap();
    (request, child.wait_with_output().unwrap())
}

#[test]
fn a_request_goes_out_and_its_answer_is_printed() {
    let tmp = TempDir::new().unwrap();
    let (request, out) = ask(
        tmp.path(),
        &["measure", "t5"],
        true,
        "t5.1 is being measured",
    );
    assert_eq!(request.ask, Ask::Measure { id: some("t5") });
    assert!(request.id.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"t5.1 is being measured\n");

    let (_, out) = ask(
        tmp.path(),
        &["stop", "t9", "why"],
        false,
        "there is no task t9",
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"there is no task t9\n");
}

#[test]
fn a_wrong_line_asks_nothing() {
    let tmp = TempDir::new().unwrap();
    let long = "x".repeat(300 * 1024);
    for (line, said) in [
        (vec!["wait", "soon"], "say a time such as"),
        (vec!["say", long.as_str()], "that is too long"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_hx-ask-goal"))
            .arg(tmp.path())
            .args(&line)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stdout).starts_with(said));
        assert!(!tmp.path().join("outbox").exists());
    }
}
