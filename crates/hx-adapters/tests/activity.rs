//! What a window shows of a session (`docs/spec/tools.md`). Every stream here is made up.

use std::io::Write;

use hx_adapters::activity::{Activity, Changed, Step, StepState, Tokens, What};
use hx_adapters::stream::{Lines, Retry};
use hx_adapters::{parse_agy_stream, NormalEventKind, ProviderKind, TestClock};
use serde_json::{json, Value};
use StepState::{Done, Failed, Running};

const LIMIT: usize = 64 * 1024;

fn take(seen: &mut Activity, lines: &[Value]) {
    lines.iter().for_each(|line| seen.take(&line.to_string()));
}

fn said(words: &str) -> What {
    What::Said(words.to_string())
}

fn command(line: &str, output: &str) -> What {
    let [line, output] = [line, output].map(str::to_string);
    What::Command { line, output }
}

fn edit(path: &str, change: &[Changed]) -> What {
    What::Edit {
        path: path.to_string(),
        change: change.to_vec(),
    }
}

fn other(name: &str, about: &str, output: &str) -> What {
    let [name, about, output] = [name, about, output].map(str::to_string);
    What::Other {
        name,
        about,
        output,
    }
}

fn step(what: What, state: StepState) -> Step {
    Step { what, state }
}

fn same(line: &str) -> Changed {
    Changed::Same(line.to_string())
}

fn out(line: &str) -> Changed {
    Changed::Out(line.to_string())
}

fn new(line: &str) -> Changed {
    Changed::In(line.to_string())
}

fn claude(id: &str, block: Value) -> Value {
    json!({"type": "assistant", "parent_tool_use_id": null, "message": {"id": id, "content": [block],
        "usage": {"input_tokens": 2, "cache_creation_input_tokens": 100,
                  "cache_read_input_tokens": 1000, "output_tokens": 5}}})
}

fn claude_tool(id: &str, name: &str, input: Value) -> Value {
    claude(
        "msg_2",
        json!({"type": "tool_use", "id": id, "name": name, "input": input}),
    )
}

fn claude_answer(id: &str, content: Value, is_error: bool, result: Value) -> Value {
    json!({"type": "user", "parent_tool_use_id": null, "tool_use_result": result,
        "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": content,
                                 "is_error": is_error}]}})
}

#[test]
fn a_claude_session() {
    let mut seen = Activity::new(ProviderKind::Claude);
    let helper = |mut line: Value| {
        line["parent_tool_use_id"] = json!("t9");
        line
    };
    take(
        &mut seen,
        &[
            json!({"type": "system", "subtype": "init"}),
            claude("msg_1", json!({"type": "thinking", "thinking": "hm"})),
            claude("msg_1", json!({"type": "text", "text": " \n"})),
            claude("msg_1", json!({"type": "text", "text": "I look."})),
            claude_tool(
                "t1",
                "Bash",
                json!({"command": "make", "description": "Build"}),
            ),
            claude_tool("t2", "Read", json!({"file_path": "a.txt"})),
            claude_tool(
                "t3",
                "Edit",
                json!({"file_path": "a.txt", "old_string": "one\ntwo", "new_string": "1"}),
            ),
            claude_tool(
                "t4",
                "MultiEdit",
                json!({"file_path": "b.txt", "edits": [{"old_string": "x", "new_string": "y"},
                                                       {"old_string": "v", "new_string": "w"}]}),
            ),
            claude_tool(
                "t5",
                "Write",
                json!({"file_path": "c.txt", "content": "hi\n"}),
            ),
            claude_tool(
                "t6",
                "mcp__my_box__find_it",
                json!({"deep": true, "query": "stone"}),
            ),
            claude_tool(
                "t9",
                "Task",
                json!({"prompt": "long", "description": "Look around"}),
            ),
            helper(claude("msg_9", json!({"type": "text", "text": "I help."}))),
            helper(claude_tool("t10", "Bash", json!({"command": "ls"}))),
        ],
    );
    // Two messages, each counted once.
    let of_two = Tokens {
        new: 214,
        cached: 2000,
    };
    assert_eq!(seen.tokens, of_two);
    let at_once = vec![
        step(said("I look."), Done),
        step(command("make", ""), Running),
        step(
            What::Read {
                path: "a.txt".into(),
            },
            Running,
        ),
        step(edit("a.txt", &[out("one"), out("two"), new("1")]), Running),
        step(
            edit(
                "b.txt",
                &[out("x"), new("y"), Changed::Gap, out("v"), new("w")],
            ),
            Running,
        ),
        step(
            What::Write {
                path: "c.txt".into(),
                text: Some("hi\n".into()),
            },
            Running,
        ),
        step(other("my_box find_it", "stone", ""), Running),
        step(other("Task", "Look around", ""), Running),
    ];
    assert_eq!(seen.steps, at_once);

    let patch = json!({"filePath": "a.txt", "structuredPatch": [
        {"oldStart": 3, "lines": [" zero", "-one", "-two", "+1"]},
        {"oldStart": 90, "lines": ["-end", "\\ No newline at end of file", "+end"]}]});
    let parts = json!([{"type": "text", "text": "found"}, {"type": "image"},
                       {"type": "text", "text": "two"}]);
    take(
        &mut seen,
        &[
            claude_answer("t6", parts, false, json!(null)),
            claude_answer("t3", json!("ok"), false, patch),
            claude_answer("t1", json!("no rule"), true, json!("Error: no rule")),
            claude_answer("t2", json!("text of a"), false, json!({"file": {}})),
            claude_answer("t4", json!("not found"), true, json!("Error: not found")),
            claude_answer("t77", json!("of nobody"), false, json!(null)),
            json!({"type": "result", "is_error": false, "usage": {"input_tokens": 9,
                   "cache_creation_input_tokens": 200, "cache_read_input_tokens": 3000,
                   "output_tokens": 91}}),
        ],
    );
    let mut later = at_once;
    later[1] = step(command("make", "no rule"), Failed);
    later[2].state = Done;
    let whole = [
        same("zero"),
        out("one"),
        out("two"),
        new("1"),
        Changed::Gap,
        out("end"),
        new("end"),
    ];
    later[3] = step(edit("a.txt", &whole), Done);
    later[4].state = Failed;
    later[6] = step(other("my_box find_it", "stone", "found\ntwo"), Done);
    assert_eq!(seen.steps, later);
    let total = Tokens {
        new: 300,
        cached: 3000,
    };
    assert_eq!(seen.tokens, total);
}

#[test]
fn a_codex_session() {
    let mut seen = Activity::new(ProviderKind::Codex);
    let line = |event: &str, item: Value| json!({"type": event, "item": item});
    let run = |status: &str, output: &str, code: Value| {
        json!({"id": "item_1", "type": "command_execution", "status": status, "exit_code": code,
               "command": "/bin/zsh -lc 'cargo test'", "aggregated_output": output})
    };
    take(
        &mut seen,
        &[
            json!({"type": "thread.started", "thread_id": "th"}),
            line("item.started", run("in_progress", "", json!(null))),
            line(
                "item.completed",
                json!({"id": "item_0", "type": "reasoning", "text": "hm"}),
            ),
            line("item.updated", run("in_progress", "one", json!(null))),
        ],
    );
    assert_eq!(seen.steps, [step(command("cargo test", "one"), Running)]);
    let quoted = json!({"id": "item_3", "type": "command_execution", "status": "declined",
                        "command": "bash -lc \"echo \\\"it's\\\" \\$HOME\""});
    take(
        &mut seen,
        &[
            // Completed without having been started.
            line(
                "item.completed",
                json!({"id": "item_2", "type": "file_change", "status": "completed", "changes": [
                    {"path": "a.txt", "kind": "add"}, {"path": "b.txt", "kind": "update"},
                    {"path": "c.txt", "kind": "delete"}]}),
            ),
            line("item.completed", run("failed", "one\ntwo", json!(101))),
            line("item.completed", quoted),
            line(
                "item.completed",
                json!({"id": "item_4", "type": "mcp_tool_call", "server": "box", "tool": "find_it",
                       "arguments": {"what": "stone"}, "status": "failed", "result": null,
                       "error": {"message": "no box"}}),
            ),
            line(
                "item.completed",
                json!({"id": "item_5", "type": "web_search", "query": "stones"}),
            ),
            line(
                "item.completed",
                json!({"id": "item_6", "type": "agent_message", "text": "Done."}),
            ),
            json!({"type": "turn.completed", "usage": {"input_tokens": 1000,
                   "cached_input_tokens": 900, "output_tokens": 50}}),
        ],
    );
    let made = What::Write {
        path: "a.txt".into(),
        text: None,
    };
    let whole = [
        step(command("cargo test", "one\ntwo"), Failed),
        step(made, Done),
        step(edit("b.txt", &[]), Done),
        step(other("Deleted", "c.txt", ""), Done),
        step(command("echo \"it's\" $HOME", ""), Failed),
        step(other("box find_it", "stone", "no box"), Failed),
        step(other("web_search", "stones", ""), Done),
        step(said("Done."), Done),
    ];
    assert_eq!(seen.steps, whole);
    let tokens = Tokens {
        new: 150,
        cached: 900,
    };
    assert_eq!(seen.tokens, tokens);
}

fn agy(index: u32, state: &str, kind: &str, rest: Value) -> Value {
    let mut step = json!({"conversation_id": "c", "step_index": index, "state": state,
                          "step_type": kind});
    step.as_object_mut()
        .unwrap()
        .extend(rest.as_object().unwrap().clone());
    json!({"event": "step_update", "step_update": step})
}

#[test]
fn an_agy_session() {
    let mut seen = Activity::new(ProviderKind::Agy);
    let tool = |name: &str, input: Value| json!({"tool_name": name, "tool_info": {"name": name, "parameters": input}});
    let words = |piece: &str| json!({"text_delta": piece});
    take(
        &mut seen,
        &[
            json!({"event": "init", "conversation_id": "c", "init": {"tools": []}}),
            agy(0, "DONE", "user_input", json!({})),
            agy(1, "ACTIVE", "agent_response", words("\n")),
            agy(1, "ACTIVE", "agent_response", words("I ")),
            agy(
                2,
                "ACTIVE",
                "tool",
                tool("run_command", json!({"CommandLine": "make"})),
            ),
            agy(1, "ACTIVE", "agent_response", words("look.")),
        ],
    );
    let begun = [
        step(said("I look."), Running),
        step(command("make", ""), Running),
    ];
    assert_eq!(seen.steps, begun);
    let usage = json!({"usage": {"input_tokens": 100, "output_tokens": 20, "thinking_tokens": 15,
                                 "cache_read_tokens": 1000, "total_tokens": 120}});
    take(
        &mut seen,
        &[
            agy(1, "DONE", "agent_response", usage.clone()),
            // The end of a tool may say no more than its output.
            agy(2, "DONE", "tool", json!({"tool_info": {"output": "made"}})),
            agy(
                3,
                "DONE",
                "tool",
                tool("read_file", json!({"Path": "a.txt", "StartLine": 1})),
            ),
            agy(
                4,
                "DONE",
                "tool",
                tool("write_file", json!({"Path": "b.txt"})),
            ),
            agy(
                5,
                "ERROR",
                "tool",
                tool("edit_file", json!({"Path": "a.txt"})),
            ),
            agy(
                6,
                "DONE",
                "tool",
                tool("search_web", json!({"Deep": "no", "Query": "stones"})),
            ),
            agy(7, "DONE", "agent_response", usage),
        ],
    );
    let whole = [
        step(said("I look."), Done),
        step(command("make", "made"), Done),
        step(
            What::Read {
                path: "a.txt".into(),
            },
            Done,
        ),
        step(
            What::Write {
                path: "b.txt".into(),
                text: None,
            },
            Done,
        ),
        step(edit("a.txt", &[]), Failed),
        step(other("search_web", "stones", ""), Done),
    ];
    assert_eq!(seen.steps, whole);
    let of_two = Tokens {
        new: 240,
        cached: 2000,
    };
    assert_eq!(seen.tokens, of_two);

    let used =
        |new: u64| json!({"input_tokens": new, "output_tokens": 0, "cache_read_tokens": new});
    let end = |usage: Value| json!({"event": "result", "result": {"status": "SUCCESS", "response": "I look.", "usage": usage}});
    take(&mut seen, &[end(used(0))]);
    assert_eq!(seen.tokens, of_two, "a total of nothing");
    take(&mut seen, &[end(used(300))]);
    let total = Tokens {
        new: 300,
        cached: 300,
    };
    assert_eq!((seen.tokens, seen.steps.len()), (total, whole.len()));
}

/// As the vendor documents it: the step is done, and says why it failed.
#[test]
fn an_agy_tool_that_failed_and_a_step_that_only_counts() {
    let failed = json!({"tool_name": "run_command", "tool_info": {"name": "run_command",
        "parameters": {"CommandLine": "make"},
        "error": {"type": "TOOL_ERROR", "message": "could not start"}}});
    let usage = json!({"usage": {"input_tokens": 116, "output_tokens": 7}});
    let lines = [
        agy(1, "DONE", "tool", failed),
        agy(2, "DONE", "checkpoint", usage),
    ];
    let mut seen = Activity::new(ProviderKind::Agy);
    take(&mut seen, &lines);
    assert_eq!(
        seen.steps,
        [step(command("make", "could not start"), Failed)]
    );
    assert_eq!(seen.tokens.new, 123);

    let raw = lines.map(|l| l.to_string()).join("\n");
    let clock = TestClock::new(chrono::Utc::now());
    let parsed = parse_agy_stream(&raw, "", Some(0), None, &clock);
    let is_failed = |e: &NormalEventKind| {
        matches!(
            e,
            NormalEventKind::Tool {
                ok: Some(false),
                ..
            }
        )
    };
    let counts = |e: &NormalEventKind| {
        matches!(
            e,
            NormalEventKind::Usage {
                cumulative: false,
                ..
            }
        )
    };
    let events: Vec<_> = parsed.events.into_iter().map(|e| e.kind).collect();
    assert!(events.iter().any(is_failed), "{events:?}");
    assert!(events.iter().any(counts), "{events:?}");
}

#[test]
fn a_line_that_says_nothing_changes_nothing() {
    for vendor in [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Agy] {
        let mut seen = Activity::new(vendor);
        for line in [
            "",
            "Warning: something",
            "{\"type\":\"assistant\",\"mess",
            "null",
            "[1]",
            "7",
            "{}",
            r#"{"type":"assistant"}"#,
            r#"{"type":"assistant","message":{"content":"text"}}"#,
            r#"{"type":"user","message":{"content":[null,{"type":"tool_result"}]}}"#,
            r#"{"type":"result","usage":null}"#,
            r#"{"type":"item.completed"}"#,
            r#"{"type":"item.completed","item":{"id":"item_1","type":"todo_list","items":[]}}"#,
            r#"{"type":"turn.completed"}"#,
            r#"{"type":"tomorrow","item":{"type":"agent_message","text":"x"}}"#,
            r#"{"event":"step_update"}"#,
            r#"{"event":"step_update","step_update":{"step_type":"agent_response"}}"#,
            r#"{"event":"result","result":"x"}"#,
        ] {
            seen.take(line);
            assert_eq!(seen, Activity::new(vendor), "{vendor}: {line}");
        }
    }
}

#[test]
fn a_step_stays_small() {
    // One byte before letters of two: the limit falls inside a letter.
    let long = format!("a{}", "é".repeat(LIMIT));
    let cut = &long[..LIMIT - 1];
    let mut seen = Activity::new(ProviderKind::Claude);
    take(
        &mut seen,
        &[
            claude_tool("t1", "Bash", json!({"command": "make"})),
            claude_answer("t1", json!(long), false, json!(null)),
            claude_tool("t2", "Edit", json!({"old_string": long, "new_string": "b"})),
            claude_tool("t3", "Edit", json!({"new_string": "\n".repeat(LIMIT * 2)})),
        ],
    );
    assert_eq!(seen.steps[0].what, command("make", cut));
    assert_eq!(seen.steps[1].what, edit("", &[out(cut)]));
    let What::Edit { change, .. } = &seen.steps[2].what else {
        panic!("{:?}", seen.steps[2]);
    };
    assert_eq!(change.len(), LIMIT);

    let mut seen = Activity::new(ProviderKind::Agy);
    for piece in [&long[..], "b", "c"] {
        let words = json!({"text_delta": piece});
        take(&mut seen, &[agy(1, "ACTIVE", "agent_response", words)]);
    }
    assert_eq!(seen.steps, [step(said(cut), Running)]);
}

#[test]
fn a_retry_is_known_until_something_else_comes() {
    let retry = |error: &str| {
        json!({"type": "system", "subtype": "api_retry", "attempt": 54, "max_retries": 299,
            "error": error})
    };
    let mut limit = retry("rate_limit");
    limit["usage_limit"] = json!({"resets_at": 1_800_000_000});
    let error = |message: &str| json!({"type": "error", "message": message});
    let codex_says = json!({"type": "item.completed",
        "item": {"id": "i", "type": "agent_message", "text": "Reconnecting... 4/5"}});
    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    for (vendor, line, shown) in [
        (claude, retry("unknown"), Some("Retrying, try 54")),
        (claude, retry("rate_limit"), Some("Retrying, try 54")),
        (
            claude,
            json!({"type": "system", "subtype": "api_retry"}),
            Some("Retrying"),
        ),
        // It waits for the limit of its plan.
        (claude, limit, None),
        (claude, json!({"type": "system", "subtype": "init"}), None),
        (claude, error("Reconnecting... 4/5 (timeout)"), None),
        (
            codex,
            error("Reconnecting... 4/5 (timeout)"),
            Some("Retrying, try 4"),
        ),
        (codex, error("Reconnecting..."), Some("Retrying")),
        (codex, error("stream disconnected"), None),
        (codex, codex_says, None),
        (codex, retry("unknown"), None),
        (ProviderKind::Agy, retry("unknown"), None),
    ] {
        let retry = Retry::of(vendor, &line);
        let words = retry.map(|r| r.to_string());
        assert_eq!(words.as_deref(), shown, "{vendor}: {line}");
        let mut seen = Activity::new(vendor);
        take(&mut seen, &[line]);
        assert_eq!(seen.retry, retry);
        take(&mut seen, &[json!({"type": "tomorrow"})]);
        assert_eq!(seen.retry, None);
    }
}

#[test]
fn a_growing_file_gives_each_line_once_and_whole() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("stream");
    let mut lines = Lines::default();
    let mut read = || {
        let mut all = Vec::new();
        lines.read(&path, |line| all.push(line.to_string()));
        all
    };
    assert!(read().is_empty(), "there is no file yet");
    let mut file = std::fs::File::create(&path).unwrap();
    // The second write ends within a letter.
    let (start, end) = "deux é\n".as_bytes().split_at(6);
    for (more, whole) in [
        (&b"one\n\ntw"[..], &["one", ""][..]),
        (b"", &[]),
        (b"o\n", &["two"]),
        (start, &[]),
        (end, &["deux é"]),
    ] {
        file.write_all(more).unwrap();
        assert_eq!(read(), whole);
    }
}
