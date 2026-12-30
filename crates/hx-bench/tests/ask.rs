//! `./ask` as a session sees it (`docs/spec/keeper.md`). What hx answers
//! is in `keeper_loop.rs`.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use hx_bench::ask::{parse, Ask, Reply, Request, Run};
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
    let say = |text: &str| Ask::Say {
        text: text.into(),
        needs_answer: false,
    };
    let instrument = |text: &str, drop| Ask::Instrument {
        name: "bench".into(),
        text: text.into(),
        drop,
    };
    let status = |text: &str| Ask::Status { text: text.into() };
    let cases: [(&[&str], Ask); 26] = [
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
        (
            &["instrument", "bench", "Counts."],
            instrument("Counts.", false),
        ),
        (
            &["instrument", "bench", "--drop", "It is wrong."],
            instrument("It is wrong.", true),
        ),
        (
            &["wake", "A place is free."],
            Ask::Wake {
                text: "A place is free.".into(),
            },
        ),
        (
            &["give", "t5.1", "It works."],
            Ask::Give {
                id: "t5.1".into(),
                text: "It works.".into(),
            },
        ),
        (&["say", "It works."], say("It works.")),
        (&["say", "-- and more\nlines"], say("-- and more\nlines")),
        (&["status", "Half is done."], status("Half is done.")),
        (&["status", ""], status("")),
        (
            &["say", "--needs-answer", "Red or blue?"],
            Ask::Say {
                text: "Red or blue?".into(),
                needs_answer: true,
            },
        ),
        (&["wait", "30m"], Ask::Wait { minutes: 30 }),
        (&["wait", "12h"], Ask::Wait { minutes: 720 }),
        (&["wait", "3d"], Ask::Wait { minutes: 4320 }),
        (&["wait", "c7"], Ask::WaitFor { id: "c7".into() }),
        (&["wait", "owner"], Ask::WaitOwner),
        (
            &["keeper", "claude-2/x"],
            Ask::Keeper {
                who: "claude-2/x".into(),
            },
        ),
        // A version is also named by its tag, as `project/` has it.
        (&["look", "hx/t5.1"], Ask::Look { id: some("t5.1") }),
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

/// After an update the engine from before still runs, and it refuses a field that it does not know.
#[test]
fn a_plain_message_is_written_as_an_older_engine_reads_it() {
    let say = parse(&words(&["say", "It works."])).unwrap();
    let json = serde_json::to_value(say).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"verb": "say", "text": "It works."})
    );
}

/// The options of `run` stand before the name. What comes after it is not for hx.
#[test]
fn what_stands_after_the_name_belongs_to_the_program() {
    let run = |version: Option<&str>, has_input: bool, args: &[&str]| Run {
        name: "bench".into(),
        version: version.map(String::from),
        stdin: has_input.then(String::new),
        args: words(args),
    };
    let given = ["--version", "t1", "--stdin", "--", "-x", "hx/t0"];
    let odd = ["", " two words ", "*"];
    let cases: [(&[&str], Run); 5] = [
        (&["bench"], run(None, false, &[])),
        (&["--version", ".", "bench"], run(Some("."), false, &[])),
        (
            &["--stdin", "--version", "hx/t3.2", "bench", "a"],
            run(Some("t3.2"), true, &["a"]),
        ),
        (&[&["bench"], &given[..]].concat(), run(None, false, &given)),
        (&[&["bench"], &odd[..]].concat(), run(None, false, &odd)),
    ];
    for (line, run) in cases {
        let line = words(&[&["run"], line].concat());
        assert_eq!(parse(&line), Ok(Ask::Run(run)), "{line:?}");
    }
}

#[test]
fn a_wrong_line_is_answered_with_the_usage_of_its_verb() {
    let cases: [(&[&str], &str); 28] = [
        (&["task"], "ask task "),
        (&["task", "  "], "ask task "),
        (&["task", "a", "b"], "ask task "),
        (&["task", "a", "--from"], "ask task "),
        (&["task", "a", "--fast"], "ask task "),
        (&["task", "a", "--done", "3"], "ask task "),
        (&["stop", "t5"], "ask stop "),
        (&["instrument"], "ask instrument "),
        (&["instrument", "bench"], "ask instrument "),
        (&["instrument", "bench", "--drop"], "ask instrument "),
        (
            &["instrument", "bench", "--done", "Six."],
            "ask instrument ",
        ),
        (&["run"], "ask run "),
        (&["run", "--stdin"], "ask run "),
        (&["run", "--version", "t1"], "ask run "),
        (&["run", "--fast", "bench"], "ask run "),
        (&["wake"], "ask wake "),
        (&["give", "t5"], "ask give "),
        (&["say", "a", "--result", "t5"], "ask say "),
        (&["say"], "ask say "),
        (&["say", ""], "ask say "),
        (&["status"], "ask status "),
        (&["status", "Half", "is done."], "ask status "),
        (&["keeper"], "ask keeper "),
        (&["wait"], "ask wait c7, or ask wait 30m, 12h or 3d"),
        (
            &["wait", "tomorrow"],
            "ask wait c7, or ask wait 30m, 12h or 3d",
        ),
        (&["wait", "0m"], "ask wait c7, or ask wait 30m, 12h or 3d"),
        (
            &["wait", "99999999999999999999d"],
            "ask wait c7, or ask wait 30m, 12h or 3d",
        ),
        (&["wait", "é"], "ask wait c7, or ask wait 30m, 12h or 3d"),
    ];
    for (line, usage) in cases {
        let said = parse(&words(line)).unwrap_err();
        assert!(said.starts_with(usage), "{line:?}: {said}");
        assert_eq!(said.lines().count(), 1, "{line:?}: {said}");
    }
    for line in [&[][..], &["finish"][..]] {
        assert_eq!(parse(&words(line)).unwrap_err().lines().count(), 11);
    }
}

/// Runs the program of a session, and answers its request as the supervisor would.
fn ask(folder: &Path, line: &[&str], ok: bool, answer: &str) -> (Request, Output) {
    ask_with(Stdio::null(), folder, line, ok, answer)
}

fn ask_with(
    input: Stdio,
    folder: &Path,
    line: &[&str],
    ok: bool,
    answer: &str,
) -> (Request, Output) {
    let program = env!("CARGO_BIN_EXE_hx-ask-goal");
    let child = Command::new(program)
        .arg(folder)
        .args(line)
        .stdin(input)
        .stdout(Stdio::piped())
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
    let (request, out) = ask(tmp.path(), &["look", "t5"], true, "t5, from t0, open");
    assert_eq!(request.ask, Ask::Look { id: some("t5") });
    assert!(request.id.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"t5, from t0, open\n");
    // It has been printed: hx sees that by the file.
    let inbox = tmp.path().join("inbox");
    assert_eq!(fs::read_dir(inbox).unwrap().count(), 0);

    let (_, out) = ask(
        tmp.path(),
        &["stop", "t9", "why"],
        false,
        "there is no task t9",
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"there is no task t9\n");
}

/// The input of an agent may never end, so it is read only when the line says so.
#[test]
fn the_input_is_passed_on_only_when_it_is_asked_for() {
    let tmp = TempDir::new().unwrap();
    for (line, given) in [
        (&["run", "bench"][..], None),
        (&["run", "--stdin", "bench"], Some("one\ntwo\n")),
    ] {
        let (theirs, mut ours) = std::io::pipe().unwrap();
        if let Some(given) = given {
            ours.write_all(given.as_bytes()).unwrap();
        }
        // Without the option this end stays open for as long as the program runs.
        let open = given.is_none().then_some(ours);
        let (request, out) = ask_with(theirs.into(), tmp.path(), line, true, "c1 is running");
        drop(open);
        let Ask::Run(run) = request.ask else {
            panic!("{request:?}");
        };
        assert_eq!(run.stdin.as_deref(), given);
        assert_eq!(out.status.code(), Some(0));
    }
}

#[test]
fn an_input_that_is_no_text_is_refused_with_a_way_out() {
    let tmp = TempDir::new().unwrap();
    let picture = tmp.path().join("picture");
    fs::write(&picture, [0xff, 0xd8, 0xff]).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_hx-ask-goal"))
        .arg(tmp.path())
        .args(["run", "--stdin", "queue"])
        .stdin(fs::File::open(&picture).unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        said.ends_with(": write it into a file and name the file\n"),
        "{said}"
    );
    assert!(!tmp.path().join("outbox").exists());
}

#[test]
fn a_wrong_line_asks_nothing() {
    let tmp = TempDir::new().unwrap();
    // Linux takes no longer argument, and each of these signs is two in a request.
    let long = "\"".repeat(128 * 1024 - 1);
    for (line, said) in [
        (vec!["wait", "soon"], "ask wait c7, or ask wait 30m"),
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
