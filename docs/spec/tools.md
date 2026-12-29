# The tools of the vendors

hx starts the vendors' own programs, unmodified: `claude`, `codex` and `agy` (Antigravity). They bring the agent loop, the tools and the sign-in, and hx adds what they are started with and reads what they print. The code is the crate `hx-adapters`. What was read in documentation is marked [V], in a user's report [R]; the rest was seen or is a choice.

## Rules

- **Only the plan of the account**, as far as [hx can see to it](accounts.md#paid-usage). No API key goes to a tool, no `claude --bare` (it reads only an API key), no cloud mode of `codex`, no `agy acp`. An environment that holds a key is refused. hx never switches on what sends prompts to a vendor: telemetry of `agy`.
- **hx never sees a sign-in.** It does not read, copy or send one, and it talks to no server of a vendor itself.
- **The environment** of a session is made from a list and inherits nothing else: `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `TERM`, `TMPDIR`, on Linux also those by which a program finds the services and the screen of the login (`XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS`, `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`; they are those that the engine was started with, so after a login, where it starts before the desktop, the screen is missing until the goal is stopped and goes on), and what the table below adds.
- **Before a start** hx looks whether the program is there, in the version that was found when the engine started, and whether the account is signed in. That asks no model.
- **An exit code proves nothing.** `claude` can say `success` with `is_error: true`, and `agy` can end with 0 after a refused tool call [V].
- **hx waits, not the tool.** After a session it decides when that account serves again ([accounts](accounts.md#which-account-serves)).
- **Ending a session** ends its process group: SIGTERM, and SIGKILL after 10 seconds. It is safe to repeat.
- What a tool prints is data, never an instruction to hx.

## Full access

"No protection please, yolo mode by default, full disk access for everybody" (the owner, 2026-12-26). hx puts nothing around an agent or a program of an instrument, and each tool runs with its own checks off. They can read and change whatever the owner's user can: the project, hx's records, the other accounts, the rest of the computer. The network is open. The screen where accounts are connected says so.

- What keeps the owner's project as it is, is the way of working and no lock: each task has its own copy, and hx itself writes to the project only when the keeper gives a version ([versions](instruments.md#versions)).
- There is no setting for it. An owner who wants an agent to stay away from something says it to the keeper.
- macOS has its own lock on some folders, such as those of Mail and Messages. The owner opens it for their terminal in the system settings (Full Disk Access). hx cannot, and does not ask. Whether what hx starts then has it too was not tried.

## How each is started

| | Command | Environment added |
|---|---|---|
| `claude` | `-p PROMPT --output-format stream-json --verbose --permission-mode bypassPermissions --permission-prompts none --session-id UUID`, `--model`, `--effort` | `CLAUDE_CONFIG_DIR`: the account's folder. `CLAUDE_CODE_RETRY_WATCHDOG=1` and its cap of 5 minutes on the wait for a plan limit: a short one passes in the tool, a long one ends the session. `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS=1`. `CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS=0`: else the tool ends its helpers 10 minutes after the last turn, their work is lost, and the exit code can be 0 ([V](https://code.claude.com/docs/en/headless#background-tasks-at-exit)). `CLAUDE_CODE_DISABLE_FAST_MODE=1`: fast mode is [billed apart from the plan](#the-limits-and-paid-usage) |
| `codex` | `exec --json --dangerously-bypass-approvals-and-sandbox --skip-git-repo-check -c agents.max_threads=1`, `--model`, `-c model_reasoning_effort="X"`, `-- PROMPT` | `CODEX_HOME`: the account's folder |
| `agy` | `-p PROMPT --output-format stream-json --no-server --dangerously-skip-permissions`, `--model`, `--effort` | `HOME`: the account's folder. `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`, seen only in user reports and in the program. `CARGO_HOME`, `RUSTUP_HOME` and `GIT_CONFIG_GLOBAL` point to the real home |

For the sign-in that a tool has on this computer anyway, the variable for the account's folder is not set. Standard input is closed, and what the tool prints goes to two files, `stdout.jsonl` and `stderr.txt`, which are kept.

**A long prompt.** Linux starts no program with an argument of 128 KiB or more. There such a prompt is replaced by a sentence that names its file, `prompt.md` of the session, and asks to read all of it first.

**Effort.** When nobody named one, `claude` and `codex` get `high`, on every account, also on the one that the tool has on this computer anyway: there it goes before what the owner saved in the tool. What the keeper or the owner names always wins. By themselves the tools take `medium` for the newest models of Claude, and `low` for the first ones in the list of Codex [V].

- A model that does not have the level gets the highest one below it, from its tool: [Claude's documentation](https://code.claude.com/docs/en/model-config#adjust-effort-level) says so, and [the source of Codex](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/core/src/session/model_catalog_settings.rs) does it with the list of models that its server sent. In the list inside Codex 0.177.4 every model has `high`. To a model that knows no effort, such as Haiku 4.5 or Sonnet 4.5, Claude Code sends none, so that the request does not fail ([V](https://code.claude.com/docs/en/env-vars), at `CLAUDE_CODE_ALWAYS_ENABLE_EFFORT`; not tried). hx shows what it passed all the same.
- For a model whose usual level is higher, such as Opus 4.7 with `xhigh`, this is less than the tool would take.
- `CLAUDE_CODE_EFFORT_LEVEL` in the owner's own settings of the tool goes before all of this [V], and hx does not see it.
- `agy` gets none: the effort can be a part of the model's name there, and whether the two can clash was not tried. By themselves its models take `high` or `medium` [V].

**Models.** hx knows no names. In `agy` every model that `agy models` lists can be named, those of other vendors too. They have a separate limit [V]. hx reads it, keeps it apart and shows it to the agents, not yet to the owner. When it is used up, only the model that met it is closed. Some advanced ones need telemetry on [V]: hx never switches it on. `agy` rejected very long sessions with a bare 429 while the plan had room [R].

## The owner's instructions and skills

An account with a folder of its own does not see what the owner has set up in the usual folder of the tool. So `hx-adapters/src/setup.rs` links it there ([when, and what stays](accounts.md)): the files by themselves, and of the folders each entry, because the tools keep things of their own in them. The usual folder is the one in the owner's home. A `CLAUDE_CONFIG_DIR` or `CODEX_HOME` of the owner's shell does not count, as for the sign-in of this computer, which is started without them.

| | From | Files | Entries of the folders |
|---|---|---|---|
| `claude` | `~/.claude` | `CLAUDE.md` | `skills`, `agents`, `commands`, `rules`, `output-styles` ([V](https://code.claude.com/docs/en/claude-directory)) |
| `codex` | `~/.codex` | `AGENTS.md`, `AGENTS.override.md` ([V](https://learn.chatgpt.com/docs/agent-configuration/agents-md)) | `skills`, an old place that is [still read](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/ext/skills/src/host_roots.rs), and `prompts`, which is [deprecated](https://developers.openai.com/codex/custom-prompts). Its newer place, `~/.agents/skills`, needs no link: `HOME` is the owner's |
| `agy` | `~` | `AGENTS.md` and `GEMINI.md`, in `.gemini` and in `.gemini/config` | `skills`, `rules` and `agents` in `.gemini/config`; `skills` in `.gemini`, `.gemini/antigravity-cli` and `.agents` ([V](https://antigravity.google/docs/customization-discovery)) |

- **Left alone:** hidden entries, such as `.trash` of Claude and `.system` of Codex, and `skills/synced` of Claude: these are the skills that come with the account. Where a folder in the account is a link itself, hx makes nothing in it: it leads out of the account.
- **Never linked:** `settings.json`, `config.toml`, `.claude.json`, `mcp_config.json`, `hooks.json`, sign-ins, plugins, history and sessions. They can hold sign-ins, keys, hooks and permissions. So a skill that comes in a plugin is missing, and so are the lists of further folders of `agy`, such as `skills.json`.
- **Links are followed**, by the documentation: folders of skills in [Claude](https://code.claude.com/docs/en/skills) and [Codex](https://developers.openai.com/codex/skills), a whole `rules` folder in [Claude](https://code.claude.com/docs/en/memory#user-level-rules), and global instructions, skills and rules in the [changelog of `agy`](https://github.com/google-antigravity/antigravity-cli/blob/main/CHANGELOG.md) (1.2.15, 1.6.1). For the other files and folders it says nothing. Codex reads `AGENTS.md` as any file, by its source.
- **Paths inside the instructions.** `@~/...` in `CLAUDE.md` leads to the same file on every account. A relative import counts from the file that contains it [V]; whether that is the link or the owner's file is not said. If it is the link, `@more.md` finds nothing on an account that was added, and `@~/.claude/more.md` does. In `agy`, `~` is the folder of the account, so there only a whole path is safe.
- **Writing.** An agent that changes one of these files changes the owner's own. Claude's tools for files refuse to write through a link and name the real file [V].

None of this was tried with a real account: not that each tool reads the links, nor how it reads a relative import. Read on 2026-12-29.

## Images

hx names an [image of the owner](window.md#images) by its path, and the agent opens it with a tool of its own. That each can is documented; hx has tried it with none of them. Read on 2026-12-29.

| Tool | What is documented |
|---|---|
| `claude` | Its `Read` returns PNG, JPEG, GIF and WebP files as pictures, up to 128 MB, and may make a large one smaller ([V](https://code.claude.com/docs/en/tools-reference#read-images)) |
| `codex` | Its tool `view_image` takes the path of an image file ([source](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/core/src/tools/handlers/view_image_spec.rs)). It is on unless the owner sets `features.view_image = false` ([V](https://developers.openai.com/codex/codex-manual.md)) |
| `agy` | Its `read_file` reads images, where the model takes that format ([changelog](https://github.com/google-antigravity/antigravity-cli/blob/main/CHANGELOG.md), 1.6.1). The formats are not listed |

## Reading the stream

All three become the same five events: `text`, `tool`, `usage`, `limit` and `end`. A line that no rule knows is counted and stops nothing.

| Tool | Raw signal | Becomes |
|---|---|---|
| `claude` | `system/api_retry` with `usage_limit.resets_at` | `limit`, plan limit, with its reset |
| | `Server is temporarily limiting requests (not your usage limit)` | `limit`, throttle |
| | `You've hit your ... limit · resets ...` | `limit`, plan limit. The time has no date: it is the next such time |
| | the result: `subtype`, `is_error`, `permission_denials` | `end`, and one refused `tool` for each denial |
| `codex` | `turn.completed` | `usage` |
| | `You've hit your usage limit ... try again at ...` | `limit`, plan limit |
| | `exceeded retry limit, last status: 429 Too Many Requests` | `limit`, throttle |
| | the end of the process | `end`, an error unless `turn.completed` came last: an `error` before it is a lost connection that the tool got over |
| `agy` | `Individual quota reached. ... Resets in 81h51m32s.` | `limit`, plan limit; the reset is counted from now |
| | a bare `RESOURCE_EXHAUSTED (code 429)` | `limit`, unknown |
| | a notice on standard error that a tool call was refused | a refused `tool` |
| | `result`, with `status` and `usage` | `usage` for the whole session, then `end` |

### A tool that gets no answer

When a tool cannot reach its server it tries again, and says so each time. Such a line is no sign of life: the model and its tools did nothing. `Retry` in `hx-adapters/src/stream.rs` tells it from every other line, for the [silence of a session](keeper.md#one-pass) and for the window.

| Tool | The line | Which try |
|---|---|---|
| `claude` | `{"type":"system","subtype":"api_retry","attempt":54,"max_retries":299,"error":"unknown"}` | `attempt` |
| `codex` | `{"type":"error","message":"Reconnecting... 4/5 (REASON)"}` | the number before the `/` |
| `agy` | not known: none was seen, and every line of it counts as a sign of life | |

**Observed** on real streams of the first two. A line of `claude` with the `error` `rate_limit` and a `usage_limit` is another thing: it waits for the limit of a plan, at most 5 minutes ([above](#how-each-is-started)), and counts as a sign of life.

### Which model answered

A vendor can let another model answer than the one that was named. hx reads what the tool says about it (`Models` in `hx-adapters/src/types.rs`), puts it on record and shows it. It repeats and forbids nothing. It sees no change that the tool does not admit.

| Tool | What is read |
|---|---|
| `claude` | the `model` of `system/init`; `original_model` and `fallback_model` of `system/model_refusal_fallback`; the `message.model` of each answer, unless it is `<synthetic>`. A line of a helper does not count: one with `parent_tool_use_id` or `agent_id`, or a fallback whose `scope` is `local`. Without a `scope` it is that of the session |
| `codex` | `item.completed` with an item of the type `error` and the message `model rerouted: A -> B (WHY)`. Without a change its stream names no model |
| `agy` | nothing: its names for one model differ from place to place |

**Documented** and not observed: the [types of Claude's messages](https://code.claude.com/docs/en/agent-sdk/typescript) and [its words on another model](https://code.claude.com/docs/en/model-config#automatic-model-fallback), and [the source of Codex](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/exec/src/event_processor_with_jsonl_output.rs), read on 2026-12-26. A field that is missing or has another shape says nothing.

Two names are one model when they differ only by a date at the end or by what stands in brackets. A name without a number, such as that of a family, leaves the choice to the tool: what it picks is no other model. What the tool itself calls a change is one, whatever the names are.

### The stream of `agy`

**Observed** on real streams of `agy`. Each line has its kind in `event`, and all but the last put their fields inside a field of that name:

```json
{"event":"init","conversation_id":"...","init":{"model":"...","cwd":"...","tools":[],"permission_mode":"..."}}
{"event":"step_update","step_update":{"conversation_id":"...","step_index":4,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":1.2,"tool_info":{"name":"run_command","parameters":{"CommandLine":"..."},"output":"..."}}}
```

- `step_type` is `tool`, `agent_response`, `user_input`, `system_message` or `checkpoint`. `state` is `ACTIVE`, several times if need be, then `DONE`. A `checkpoint` has `usage` too, and it counts.
- An `agent_response` brings its words in pieces, `text_delta`; the pieces of one `step_index` belong together. At `DONE` it has `usage` with `input_tokens` (without the cached ones), `output_tokens` (with the `thinking_tokens`), `cache_read_tokens` and `total_tokens` (input and output).
- Tools seen: `run_command` with `CommandLine`, `read_file` with `Path`, `write_file` and `edit_file` with `Path` and neither content nor output.

**Documented** by the vendor (its page on headless use, read on 2026-12-26), not observed:

- The fields of the result stand inside `result`: `conversation_id`, `status`, `response`, `error` (a text, only after a failure), `finished_reason`, `duration_seconds`, `num_turns`, `usage`. The adapter also takes them beside `event`.
- A tool that failed is `DONE` with `tool_info.error`, which has a `type` and a `message`. `ERROR`, `FAILED`, `CANCELED`, `INTERRUPTED`, `INVALID` and `HALTED` as the state of a step are taken as failures too; any other word means that it still runs.
- A run that failed ends with exit code 3 and a line `AGY_ERROR: {...}` on standard error.
- The older shape with `type` in place of `event` is read too.

## How a session ended

`how_it_ended` in `hx-adapters/src/accounts.rs` says it. The first rule that matches:

1. `SignedOut`, if a sign-in error is seen.
2. `Limit`, if a plan limit comes after the model's last text, with the latest reset time. A time that the tool sent as data goes before one read from its words. A limit that the session waited out is not its end.
3. `Throttle`, if another refusal of the 429 kind comes there.
4. `Ended`, if the exit code is 0 and the last `end` is no error.
5. `Failed`, with the tool's own last error, or its last line on standard error.

The lines of standard error have no place in the stream. In a session that answered and ended well, a sign-in error, and a throttle on standard error, are something the tool got over. A plan limit is believed even there. A line that says that a token has expired is no sign-out for Codex: it gets a new one by itself.

## The limits and paid usage

Seen with the real tools in the night of 2026-12-26. After a session that ended by itself, before a start when the last reading is old, and again and again while an account is at work (every 2 minutes with paid usage, else every 10), hx asks the tool about its limits. That costs no tokens.

| | Asked with | Paid usage is on when |
|---|---|---|
| Claude | `claude -p "/usage" --output-format stream-json --verbose`, field `usage_report.rate_limits`. A limit with a `scope` is for one model (`scope.model.display_name`) and does not count for the account: with paid usage on, it closes that model. A report without a list of limits is no answer | `extra_usage.is_enabled`, unless `extra_usage` also has a `disabled_reason` that is a text, or `spend_limit_reached: true`: then nothing can be spent, and it counts as off. The reasons `unknown` and `fetch_error` do not count: with them the vendor could not find out (their names are from memory). These two were seen in what the tool keeps of the same answer. Whether `/usage` prints them was not tried; without them nothing changes |
| Codex | `account/rateLimits/read` of its app server | `credits.hasCredits` |
| Antigravity | `agy usage --json` | it does not say |

What hx does when it is on is in [accounts](accounts.md#paid-usage). On an account where it is off, an answer that cannot be read stops nothing. Only a plain `false` in these fields switches it off.

**In the stream** only Claude says something about it. A line that was seen, without the fields that hx does not read:

```json
{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1798342800,"rateLimitType":"five_hour","utilization":0.91,"overageStatus":"rejected","isUsingOverage":false,"unifiedWindows":{"five_hour":{"utilization":0.91,"resetsAt":1798342800},"seven_day":{"utilization":0.11,"resetsAt":1798480800}},"overageEnabled":true}}
```

| Field | What hx takes from it |
|---|---|
| `isUsingOverage: true` | the session is billed: it ends, whatever else stands there. The model is closed until the limit that is nearly used up starts again, by this line, by the record or by the reading that follows. When every limit has room the model is not in the plan: then until the last reset that is known, because the next start would be billed too |
| `overageStatus: "rejected"` | the vendor refuses extra usage at the moment, whatever `overageEnabled` says: nothing can be billed, and the line ends nothing. It does not go before `/usage`: when that says that paid usage is on, the account still stops at 10 % left |
| `overageEnabled: true` with another status | paid usage is on, and that is noted |
| `utilization` | 0.90 or more ends what runs, if paid usage is on by this line or by the record. The first one belongs to `rateLimitType`: that of a single model closes the model of the session. In `unifiedWindows` only the 5 hours and the week count |

[Documented](https://code.claude.com/docs/en/agent-sdk/typescript#sdkratelimitevent) are `status`, `resetsAt`, `utilization` and `overageEnabled`, which stands only in a warning. The others are only observed, and no line with `isUsingOverage: true` was seen.

**Billed although the plan has room** (read on 2026-12-29):

| What | By the vendor's page | What hx does |
|---|---|---|
| Fast mode of Claude | "Fast mode usage draws directly from usage credits, even if you have remaining usage on your plan" ([V](https://code.claude.com/docs/en/fast-mode#requirements)) | `CLAUDE_CODE_DISABLE_FAST_MODE=1` switches it off in every session of hx, and in every instrument. An owner's choice of it can hold for all sessions |
| A cloud review of Claude, `claude ultrareview` | it "bills against usage credits rather than your plan's included usage", "typically \$5 to \$25", and on Team and Enterprise there is no free one ([V](https://code.claude.com/docs/en/ultrareview#pricing-and-free-runs)) | nothing, and hx does not see it: an agent can start it in its shell, and it is in no stream and no limit |
| Some models of Claude | Fable "can bill to usage credits instead", by plan and seat, and with `-p` "Claude Code bills it without asking" ([V](https://code.claude.com/docs/en/model-config#fable-and-usage-credits)) | nothing before the start: hx knows no names of models. `isUsingOverage` ends the session, and the first answer can be billed |
| A context of 1M tokens | in the plan for some models and plans, and billed for others ([V](https://code.claude.com/docs/en/model-config#extended-context)) | the same |
| Codex | "Your included usage comes first", then it "can automatically use credits you already have" ([V](https://help.openai.com/en/articles/12642688-using-credits-for-flexible-usage-in-chatgpt)). The [page on prices](https://learn.chatgpt.com/docs/pricing) names nothing that takes credits while the plan has room | nothing more is needed. Its stream says nothing about credits, so there only the readings count |

A plan without a 5-hour limit is told by what is missing: no `session` from Claude, only one limit, of 7 days, from Codex, no such bucket from Antigravity. That is how hx reads these answers; none was seen from a real account of such a plan. How that is noted is in [accounts](accounts.md#which-account-serves). When Codex gives a limit neither a name nor a length, which one it is was a guess, and nothing is said about the 5 hours.

`agy login --status` prints the owner's address: hx shows it to the owner and stores it nowhere, only [a fingerprint](accounts.md#numbers-and-names) with a name that the owner gave.

## What a session does

`Activity` in `hx-adapters/src/activity.rs` reads the raw stream while it grows, so that a window can show the owner what the model does. It takes one line at a time and has no clock, file or network. It decides nothing: how a session ended comes from the normalised stream ([above](#how-a-session-ended)).

- `steps`: the model's words, commands with their output, files read, changed and written, and any other tool with its name and the one argument that says most. A step is `Running`, `Done` or `Failed`. Steps are only appended; one that is there keeps its place and changes its content and state. Thinking is no step.
- What a tool does not say stays open: Codex and Antigravity do not say how a file was changed. A file that Codex deleted is the tool `Deleted` with its path. For Claude the change is that of the request, until the tool answers with the lines around it.
- `tokens`: `new` is input that did not come from the cache, what was written to the cache, and output; `cached` is what was read from it. Claude repeats the usage of a message on each of its lines: it counts once. The total in the last line of Claude or Antigravity takes the place of the sum, unless it is zero.
- `retry`: the last line only said that the tool [tries again](#a-tool-that-gets-no-answer). The next line that says something else ends it. The tool does not say when it got through, so it can stand while the model already thinks.
- `models`: which model answered ([above](#which-model-answered)), so that the window can say a change while the session is at work.
- The lines of a helper that Claude started (`parent_tool_use_id`) are left out.
- A text, an output or a change is cut to its first 64 KiB, so that a window that is open for days stays small.
- A line that is no JSON or that no rule knows changes nothing.
