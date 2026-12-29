//! What a session does, read from its raw stream while it grows (`docs/spec/tools.md`).

use std::collections::HashMap;

use serde_json::Value;

use crate::agy::{agy_result, agy_step_state};
use crate::stream::Retry;
use crate::types::{Models, ProviderKind};

/// The most that one step keeps of a text, an output or a change, in bytes.
const LIMIT: usize = 64 * 1024;

/// What a session has done so far.
#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub steps: Vec<Step>,
    pub tokens: Tokens,
    pub models: Models,
    /// The last line only said that the tool tries again.
    pub retry: Option<Retry>,
    vendor: ProviderKind,
    /// Where the step with this id of the vendor stands in `steps`.
    places: HashMap<String, usize>,
    /// What `tokens` has of each message.
    counted: HashMap<String, Tokens>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub what: What,
    pub state: StepState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    /// The model's own words.
    Said(String),
    Command {
        line: String,
        output: String,
    },
    Read {
        path: String,
    },
    /// `change` is empty when the tool does not say it.
    Edit {
        path: String,
        change: Vec<Changed>,
    },
    /// `text` is `None` when the tool does not say it.
    Write {
        path: String,
        text: Option<String>,
    },
    /// Any other tool: its name and the one argument that says most.
    Other {
        name: String,
        about: String,
        output: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Changed {
    Same(String),
    Out(String),
    In(String),
    /// Lines between two places of the file.
    Gap,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Read anew or written.
    pub new: u64,
    /// Read again from the vendor's cache.
    pub cached: u64,
}

impl Activity {
    pub fn new(vendor: ProviderKind) -> Self {
        Self {
            steps: Vec::new(),
            tokens: Tokens::default(),
            models: Models::default(),
            retry: None,
            vendor,
            places: HashMap::new(),
            counted: HashMap::new(),
        }
    }

    /// Takes in one whole line of the raw stream. A line that is no JSON or that it does not know
    /// changes nothing.
    pub fn take(&mut self, line: &str) {
        let Ok(line) = serde_json::from_str::<Value>(line.trim()) else {
            return;
        };
        self.models.take(self.vendor, &line);
        self.retry = Retry::of(self.vendor, &line);
        match self.vendor {
            ProviderKind::Claude => self.take_claude(&line),
            ProviderKind::Codex => self.take_codex(&line),
            ProviderKind::Agy => self.take_agy(line),
        }
    }

    fn take_claude(&mut self, line: &Value) {
        // Lines of a helper of the model.
        if !line["parent_tool_use_id"].is_null() {
            return;
        }
        let message = &line["message"];
        match text(&line["type"]) {
            "assistant" => {
                self.count(text(&message["id"]), claude_tokens(&message["usage"]));
                for block in list(&message["content"]) {
                    match text(&block["type"]) {
                        "text" => self.say("", text(&block["text"])),
                        "tool_use" => {
                            self.put(text(&block["id"]), claude_tool(block), StepState::Running)
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                for block in list(&message["content"]) {
                    if text(&block["type"]) != "tool_result" {
                        continue;
                    }
                    let Some(step) = self.step(text(&block["tool_use_id"])) else {
                        continue;
                    };
                    step.state = match block["is_error"].as_bool() {
                        Some(true) => StepState::Failed,
                        _ => StepState::Done,
                    };
                    step.what.set_output(&joined(&block["content"]));
                    let patch = patch(&line["tool_use_result"]["structuredPatch"]);
                    match &mut step.what {
                        What::Edit { change, .. } if !patch.is_empty() => *change = patch,
                        _ => {}
                    }
                }
            }
            "result" => self.total(claude_tokens(&line["usage"])),
            _ => {}
        }
    }

    fn take_codex(&mut self, line: &Value) {
        let item = &line["item"];
        let id = text(&item["id"]);
        let is_over = match text(&line["type"]) {
            "item.completed" => true,
            "item.started" | "item.updated" => false,
            "turn.completed" => {
                let usage = &line["usage"];
                let cached = number(&usage["cached_input_tokens"]);
                let read = number(&usage["input_tokens"]).saturating_sub(cached);
                self.tokens.new += read + number(&usage["output_tokens"]);
                self.tokens.cached += cached;
                return;
            }
            _ => return,
        };
        let has_failed = matches!(text(&item["status"]), "failed" | "declined")
            || item["exit_code"].as_i64().is_some_and(|code| code != 0);
        let state = match (has_failed, is_over) {
            (true, _) => StepState::Failed,
            (_, true) => StepState::Done,
            _ => StepState::Running,
        };
        match text(&item["type"]) {
            "agent_message" => self.say(id, text(&item["text"])),
            "command_execution" => {
                let what = What::Command {
                    line: inner_command(text(&item["command"])),
                    output: cut(text(&item["aggregated_output"])),
                };
                self.put(id, what, state);
            }
            "file_change" => {
                for (n, change) in list(&item["changes"]).iter().enumerate() {
                    let path = text(&change["path"]).to_string();
                    let what = match text(&change["kind"]) {
                        "add" => What::Write { path, text: None },
                        "delete" => What::Other {
                            name: "Deleted".to_string(),
                            about: path,
                            output: String::new(),
                        },
                        _ => What::Edit {
                            path,
                            change: Vec::new(),
                        },
                    };
                    let id = match id {
                        "" => String::new(),
                        id => format!("{id}/{n}"),
                    };
                    self.put(&id, what, state);
                }
            }
            "mcp_tool_call" => {
                let output = match text(&item["error"]["message"]) {
                    "" => joined(&item["result"]["content"]),
                    error => cut(error),
                };
                let what = What::Other {
                    name: format!("{} {}", text(&item["server"]), text(&item["tool"])),
                    about: about(&item["arguments"]),
                    output,
                };
                self.put(id, what, state);
            }
            "web_search" => {
                let what = What::Other {
                    name: "web_search".to_string(),
                    about: cut(text(&item["query"])),
                    output: String::new(),
                };
                self.put(id, what, state);
            }
            _ => {}
        }
    }

    fn take_agy(&mut self, line: Value) {
        let line = agy_result(line);
        let step = &line["step_update"];
        let id = step["step_index"].to_string();
        let state = agy_step_state(step);
        self.count(&id, agy_tokens(&step["usage"]));
        match (text(&line["event"]), text(&step["step_type"])) {
            ("step_update", "agent_response") => {
                self.say_more(&id, text(&step["text_delta"]), state);
            }
            ("step_update", "tool") => {
                let tool = &step["tool_info"];
                if self.step(&id).is_none() || tool["parameters"].is_object() {
                    let name = [&step["tool_name"], &tool["name"]].map(text);
                    let name = name.into_iter().find(|n| !n.is_empty());
                    let what = agy_tool(name.unwrap_or("tool"), &tool["parameters"]);
                    self.put(&id, what, state);
                }
                if let Some(step) = self.step(&id) {
                    step.state = state;
                    step.what.set_output(&joined(&tool["output"]));
                    step.what.set_output(&cut(text(&tool["error"]["message"])));
                }
            }
            ("result", _) => {
                self.total(agy_tokens(&line["usage"]));
                let is_said = |s: &Step| matches!(s.what, What::Said(_));
                if !self.steps.iter().any(is_said) {
                    self.say("", text(&line["response"]));
                }
            }
            _ => {}
        }
    }

    fn step(&mut self, id: &str) -> Option<&mut Step> {
        self.steps.get_mut(*self.places.get(id)?)
    }

    /// Replaces the step with this id, or appends a new one. A step without an id is always new.
    fn put(&mut self, id: &str, what: What, state: StepState) {
        if let Some(step) = self.step(id) {
            *step = Step { what, state };
            return;
        }
        if !id.is_empty() {
            self.places.insert(id.to_string(), self.steps.len());
        }
        self.steps.push(Step { what, state });
    }

    fn say(&mut self, id: &str, words: &str) {
        if !words.trim().is_empty() {
            self.put(id, What::Said(cut(words)), StepState::Done);
        }
    }

    /// Adds words to the step with this id, which begins with the first that are not blank.
    fn say_more(&mut self, id: &str, words: &str, state: StepState) {
        let Some(step) = self.step(id) else {
            if !words.trim().is_empty() {
                self.put(id, What::Said(cut(words)), state);
            }
            return;
        };
        step.state = state;
        if let What::Said(said) = &mut step.what {
            // A text that was cut may be up to 3 bytes short of the limit. It stays as it is.
            if said.len() + 3 < LIMIT {
                said.push_str(&words[..words.floor_char_boundary(LIMIT - said.len())]);
            }
        }
    }

    /// The last count of a message is the right one.
    fn count(&mut self, id: &str, tokens: Tokens) {
        if tokens == Tokens::default() {
            return;
        }
        let old = self.counted.insert(id.to_string(), tokens);
        let old = old.unwrap_or_default();
        self.tokens.new = (self.tokens.new + tokens.new).saturating_sub(old.new);
        self.tokens.cached = (self.tokens.cached + tokens.cached).saturating_sub(old.cached);
    }

    /// The tool's own total takes the place of the sum. One that says nothing does not.
    fn total(&mut self, tokens: Tokens) {
        if tokens != Tokens::default() {
            self.tokens = tokens;
            self.counted.clear();
        }
    }
}

impl What {
    fn set_output(&mut self, text: &str) {
        if let What::Command { output, .. } | What::Other { output, .. } = self {
            if !text.is_empty() {
                *output = text.to_string();
            }
        }
    }
}

fn claude_tool(block: &Value) -> What {
    let input = &block["input"];
    let path = || text(&input["file_path"]).to_string();
    match text(&block["name"]) {
        "Bash" => What::Command {
            line: cut(text(&input["command"])),
            output: String::new(),
        },
        "Read" => What::Read { path: path() },
        "Edit" => What::Edit {
            path: path(),
            change: cut_change(replaced(input)),
        },
        "MultiEdit" => {
            let edits: Vec<_> = list(&input["edits"]).iter().map(replaced).collect();
            What::Edit {
                path: path(),
                change: cut_change(edits.join(&Changed::Gap)),
            }
        }
        "NotebookEdit" => What::Edit {
            path: text(&input["notebook_path"]).to_string(),
            change: Vec::new(),
        },
        "Write" => What::Write {
            path: path(),
            text: input["content"].as_str().map(cut),
        },
        name => other(name, input),
    }
}

fn agy_tool(name: &str, input: &Value) -> What {
    let path = text(&input["Path"]).to_string();
    match name {
        "run_command" => What::Command {
            line: cut(text(&input["CommandLine"])),
            output: String::new(),
        },
        "read_file" => What::Read { path },
        "write_file" => What::Write { path, text: None },
        "edit_file" => What::Edit {
            path,
            change: Vec::new(),
        },
        name => other(name, input),
    }
}

fn other(name: &str, input: &Value) -> What {
    let of_server = name.strip_prefix("mcp__").and_then(|n| n.split_once("__"));
    What::Other {
        name: match of_server {
            Some((server, tool)) => format!("{server} {tool}"),
            None => name.to_string(),
        },
        about: about(input),
        output: String::new(),
    }
}

/// The argument that says most: one with a telling name, or else the first text.
pub(crate) fn about(input: &Value) -> String {
    const TELLING: [&str; 8] = [
        "description",
        "query",
        "pattern",
        "url",
        "commandline",
        "command",
        "path",
        "file_path",
    ];
    let Some(input) = input.as_object() else {
        return String::new();
    };
    let named = |name: &str| input.iter().find(|(key, _)| key.eq_ignore_ascii_case(name));
    let telling = TELLING.iter().filter_map(|name| named(name)?.1.as_str());
    let any = input.values().filter_map(Value::as_str);
    telling.chain(any).next().map(cut).unwrap_or_default()
}

fn claude_tokens(usage: &Value) -> Tokens {
    Tokens {
        new: number(&usage["input_tokens"])
            + number(&usage["cache_creation_input_tokens"])
            + number(&usage["output_tokens"]),
        cached: number(&usage["cache_read_input_tokens"]),
    }
}

fn agy_tokens(usage: &Value) -> Tokens {
    Tokens {
        new: number(&usage["input_tokens"]) + number(&usage["output_tokens"]),
        cached: number(&usage["cache_read_tokens"]),
    }
}

fn replaced(edit: &Value) -> Vec<Changed> {
    let old = text(&edit["old_string"]).lines();
    let new = text(&edit["new_string"]).lines();
    old.map(|l| Changed::Out(l.to_string()))
        .chain(new.map(|l| Changed::In(l.to_string())))
        .collect()
}

fn patch(places: &Value) -> Vec<Changed> {
    let of_place = |place: &Value| -> Vec<Changed> {
        let lines = list(&place["lines"]).iter().filter_map(Value::as_str);
        let changed = lines.filter_map(|line| match line.as_bytes().first() {
            Some(b'-') => Some(Changed::Out(line[1..].to_string())),
            Some(b'+') => Some(Changed::In(line[1..].to_string())),
            // "\ No newline at end of file"
            Some(b'\\') => None,
            _ => Some(Changed::Same(
                line.strip_prefix(' ').unwrap_or(line).to_string(),
            )),
        });
        changed.collect()
    };
    let places: Vec<_> = list(places).iter().map(of_place).collect();
    cut_change(places.join(&Changed::Gap))
}

fn cut_change(change: Vec<Changed>) -> Vec<Changed> {
    let mut room = LIMIT;
    let mut kept = Vec::new();
    for mut line in change {
        if room == 0 {
            break;
        }
        if let Changed::Same(l) | Changed::Out(l) | Changed::In(l) = &mut line {
            if l.len() > room {
                *l = l[..l.floor_char_boundary(room)].to_string();
                kept.push(line);
                break;
            }
            // Its end counts too: a file of empty lines is no small one.
            room = room.saturating_sub(l.len() + 1);
        }
        kept.push(line);
    }
    kept
}

fn cut(text: &str) -> String {
    text[..text.floor_char_boundary(LIMIT)].to_string()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn number(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// The text of a tool's answer: one text, or a list of parts of which some are texts.
fn joined(content: &Value) -> String {
    let parts = list(content)
        .iter()
        .filter_map(|part| part["text"].as_str());
    match content.as_str() {
        Some(text) => cut(text),
        None => cut(&parts.collect::<Vec<_>>().join("\n")),
    }
}

/// `cargo test` of `/bin/zsh -lc 'cargo test'`. Any other command stays as it is.
fn inner_command(command: &str) -> String {
    let unwrapped = || {
        let (shell, rest) = command.split_once(' ')?;
        let (flag, word) = rest.split_once(' ')?;
        let is_shell = matches!(shell.rsplit('/').next()?, "sh" | "bash" | "zsh");
        let is_wrapper = is_shell && matches!(flag, "-c" | "-lc");
        is_wrapper.then(|| unquoted(word)).flatten()
    };
    cut(&unwrapped().unwrap_or_else(|| command.to_string()))
}

/// What a shell makes of this one word. `None` when it is more than one, or has no end.
fn unquoted(word: &str) -> Option<String> {
    let mut out = String::new();
    let mut quote = None;
    let mut chars = word.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => out.push(chars.next()?),
            (Some('"'), '\\') => match chars.next_if(|c| "\\\"$`".contains(*c)) {
                Some(c) => out.push(c),
                None => out.push('\\'),
            },
            (None, c) if c.is_whitespace() => return None,
            (_, c) => out.push(c),
        }
    }
    quote.is_none().then_some(out)
}
