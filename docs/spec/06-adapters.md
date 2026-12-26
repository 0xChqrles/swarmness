# 06. Adapters

This file specifies the adapter: the thin layer between the runner and one vendor's official command-line tool. It gives the seven operations every adapter has, the outcome classes, what is known of each of the three tools, how an adapter is pinned and gated, and the stub tool used in tests. It elaborates sections 4.1, 9 and 10 of the [founding issue](../FOUNDING_ISSUE.md) (decisions D30, D31, D33 and D34, with D2 to D5 for the worker zone) and sections 4, 5, 6 and 11.4 of the [evidence appendix](../EVIDENCE.md). Pacing and waiting are in [07-quota.md](07-quota.md), classes and clearance in [08-privacy-and-release.md](08-privacy-and-release.md), legs and the file drop in [05-work-lifecycle.md](05-work-lifecycle.md) and [01-architecture.md](01-architecture.md).

**Status of the vendor facts.** Every command, flag, field and text below was read in documentation and help output for `claude` 2.1.358, `codex` 0.177.4 and `agy` 1.6.3. None was run with a model call, apart from one sandbox check of Codex. What was seen later on real streams is marked as observed (6.1). `hx doctor` checks them ([M0](../milestones/M0.md), items D-01 to D-18). A line starting `VERIFY (M0):` names the doctor item that settles it.

**A goal started with `hx`** (the alpha, 2026-12-25) uses the same adapters in another way: with full access, under the owner's own macOS user, and with several accounts per vendor. [Section 11](#11-a-goal-started-with-hx) says what differs and why. Sections 1 to 10 hold for everything else.

## 1. Rules for every adapter

| # | Rule | Decision |
|---|---|---|
| 1 | The adapter spawns the vendor's official, unmodified binary directly. The tool keeps its own agent loop, tools, sandbox and resume. Nothing else runs a model | D30 |
| 2 | Every flag is passed explicitly. Interactive shell aliases do not reach a binary spawned by a program | D30 |
| 3 | The environment of a leg is built from an allow-list. No API-key variable reaches a leg | D30 |
| 4 | An exit code or a "success" field is never proof of work. A leg counts only if its `result.json` validates and its commit exists | D31 |
| 5 | The adapter never reads, copies or forwards a vendor sign-in or token, never attempts an automated sign-in, and never talks to a vendor's servers itself | D30; founding issue, section 4.2 |
| 6 | The harness owns every wait. The adapter classifies how a session ended; it never retries by itself | D33 |
| 7 | The tool version is pinned. An adapter whose tool changed version receives no work until `hx doctor` passes | D34 |
| 8 | The tool's own fan-out is capped, and its subagents count as sessions | D34 |
| 9 | Never `claude --bare`. Never a vendor's cloud mode. Never a feedback or rating command | D30, D36 |

An adapter is a small translation layer. It holds no scheduling rule, no pacing rule and no retry rule.

## 2. The contract

Every adapter has the same seven operations ([EVIDENCE.md](../EVIDENCE.md), section 11.4):

```
preflight()         -> ok | refusal(reason)
probe_quota()       -> [window, used_fraction, resets_at, source]
start(leg)          -> handle
events(handle)      -> normalised stream (text, tool, usage, limit, end)
resume(handle, msg) -> continue the same session, inside one leg only
stop(handle)        -> terminate the process group
classify(handle)    -> OK | QUOTA(resets_at) | THROTTLE | CONTEXT | AUTH | DENIED | REFUSED | HUNG | NO_ARTIFACT | ERROR
```

The implementation language is the builder's choice. The shapes below are JSON. All field names in this section are PROPOSED; where a record is stored in the ledger, [02-data-model.md](02-data-model.md) is authoritative.

### 2.1 `preflight()`

Run at every supervisor start, after any version change, and before every `start`.

| Check | Refusal reason | Doctor item |
|---|---|---|
| the binary exists at the pinned path | `binary_missing` | |
| its `--version` output equals the pin | `version_changed` | |
| a passing `hx doctor` record exists for this tool and this version | `doctor_missing`, `doctor_failed` | D-03 to D-18 |
| the environment a leg would get holds no API-key variable | `api_key_present` | D-18 |
| the owner's dated attestation that paid overflow is off exists for this vendor | `overflow_not_attested` | D-02 |
| the sign-in works under the worker user | `not_signed_in` | D-03 |
| the adapter is not in quarantine | `quarantined` | |

Output:

```jsonc
{"ok": true,  "tool": "claude", "tool_version": "2.1.358", "clearance": "private", "checked_at": "..."}
{"ok": false, "tool": "claude", "reason": "api_key_present", "detail": "ANTHROPIC_API_KEY", "checked_at": "..."}
```

- `clearance` is the highest class the owner has cleared for this vendor (`open` or `private`), with the attestation behind it. The runner compares it with the class of the brief; the adapter does not ([08](08-privacy-and-release.md)).
- **On a refusal no leg starts on this tool.** `api_key_present` and `overflow_not_attested` raise an alert. `version_changed` puts the adapter in quarantine.
- Preflight makes no model call. PROPOSED: where the quota probe needs a valid sign-in and no model call, the probe doubles as the sign-in check.
- PROPOSED: the API-key check refuses any variable whose name contains `API_KEY` or `APIKEY` in any letter case, as well as the names listed per tool below. Since the environment is built from an allow-list, this check is a second barrier and guards the allow-list itself.

### 2.2 `probe_quota()`

Returns one row per window of the plan, without starting a conversation where the tool allows it.

```jsonc
[
  {"provider": "codex", "window": "week", "used_fraction": 0.37, "resets_at": "2027-01-11T08:00:00Z", "source": "account/rateLimits/read"}
]
```

- `used_fraction` is in [0, 1]. `resets_at` is in the future. The harness stamps the time of observation.
- A value the tool did not give is `null`, never a guess. What the runner does with a `null` is in [07-quota.md](07-quota.md).
- `source` names the reading the number came from, for example `agy usage --json`, `account/rateLimits/read`, `system/api_retry`, `limit text` or `status line`.
- The runner stores each row as a `quota.sampled` event, in which the fraction is called `used` ([02-data-model.md](02-data-model.md), section 5.7).
- A probe that fails does not raise a class by itself. PROPOSED: two failed probes in a row with a sign-in error are `AUTH`.

How each tool is read is in sections 4 to 6.

### 2.3 `start(leg)`

Input, prepared by the runner:

```jsonc
{
  "leg": "<leg id>",
  "question": "<question id>",
  "tool": "claude",
  "model": "<model name for this tool>",
  "clone": "<root of the leg's clone in zone W>",
  "brief": "brief.md",
  "ceilings": {"agent_seconds": 5400, "input_tokens": null, "quota_points": null}
}
```

What `start` does, in order:

1. runs `preflight()`; on a refusal it returns the refusal and spawns nothing;
2. builds the environment from the allow-list (section 2.8);
3. spawns the tool as the worker user, in its own process group, with the clone's root as working directory and standard input closed;
4. sends standard output and standard error to files owned by the harness, so that a supervisor restart loses no output ([01](01-architecture.md), section 4.4);
5. returns the handle.

```jsonc
{"leg": "<leg id>", "tool": "claude", "tool_version": "2.1.358", "pgid": 0, "session": "<vendor session id or null>",
 "raw_stdout": "raw/stdout.jsonl", "raw_stderr": "raw/stderr.txt", "started_at": "..."}
```

- PROPOSED: the prompt is the text of `brief.md` itself, passed as the tool's prompt argument. The same text stays in the clone as `brief.md`. The model then sees the brief without needing a tool call that could be denied.
- The 90-minute ceiling of D15 is enforced by the runner with `stop`, not by a vendor flag.
- `start` does not wait for the session. It fails only if the process could not be spawned; that is `ERROR`.
- The checks that come before `start` (lease, pace, class, provider state) belong to the runner and are in [07-quota.md](07-quota.md), section 8.

### 2.4 `events(handle)`

Reads the raw vendor stream and yields the normalised stream, one JSON object per line. The format is fixed in [02-data-model.md](02-data-model.md), section 9.3, and is the same for all three tools:

| `kind` | Fields | Meaning |
|---|---|---|
| `text` | `chars`, `text` | something the model wrote |
| `tool` | `name`, `phase` (`start`, `end`), `ok`, `denied`, `summary` | one tool call |
| `usage` | `tokens` by type, `cumulative` | token counts as the tool reports them |
| `limit` | `what` (`quota`, `throttle`, `unknown`), `window`, `used`, `resets_at`, `raw_text` | a limit or throttle seen during the session, whether or not it ended the session |
| `end` | `exit_code`, `signal`, `reported`, `is_error` | what the tool said of itself at the end. This is not the class |

Every line also carries `v`, `n` (counts from 1) and `ts`, stamped by the harness on arrival. A time printed by a tool is never used.

`what: unknown` stands for a 429-like signal that does not say whether quota is left. `classify` decides later.

Rules:

- Every raw line is kept, in order, in the raw stream. A raw line that no rule maps produces no normalised event and is counted; it never stops the session.
- A `limit` event is passed to the quota ledger at once ([07](07-quota.md)).
- Both streams take the class of the leg's question. Neither is ever passed to another leg (D7): a successor receives the recompiled brief, the diff of the last snapshot against the base, and the question's verdicts.
- The adapter does not interpret `text`. Text from a model, a rival's tree or a tool's output is data, never an instruction to the harness.

### 2.5 `resume(handle, msg)`

Continues the same vendor session with one message. It is used inside one leg only:

| Use | Message |
|---|---|
| `NO_ARTIFACT`: one continuation asking for the result | a fixed text asking for `result.json` and `./ask done` |
| a parked leg (`waiting`) whose job has ended, when the runner decides to resume and not to start afresh (D15) | the verdict as the file drop reported it |

- It returns a new handle with the same `leg` and `session`.
- If the tool cannot resume the session (unknown id, a different conversation answers, an error), the result is `ERROR` and the runner starts a fresh leg from files. A failed resume is never repeated.
- A session is never resumed for another question, another leg or another family.
- Whether a parked leg is resumed or replaced is the runner's rule ([05](05-work-lifecycle.md)). The adapter supplies the last `usage` event for that decision.

### 2.6 `stop(handle)`

Ends the whole process group of the leg.

- PROPOSED, as in [01-architecture.md](01-architecture.md), section 9: ask first (the terminate signal to the group), force after 10 seconds.
- It ends by group only, never by process name.
- It is safe to repeat. Stopping a session that has already ended does nothing.
- After `stop` the runner snapshots the clone. `stop` itself touches no file.
- A session stopped by the harness records the reason (`ceiling`, `verdict`, `hung`, `owner_stop`, `limit`) in the handle, so that `classify` does not mistake the harness's own signal for a failure. Claude Code ends with exit code 143 on the terminate signal and records no result [V].

### 2.7 `classify(handle)`

Returns exactly one class for a session that has ended, from section 3. Inputs:

- the normalised and raw streams, standard error included;
- how the process ended, and whether the harness stopped it and why;
- whether `result.json` validates and whether the commit it names exists (both checked by the runner, D31), or whether the runner accepted a `done` with `state: waiting`;
- a fresh `probe_quota()` when the streams leave quota and throttle undecided.

It is a pure function of these inputs, so recorded sessions can be replayed through it in tests (section 8).

### 2.8 The environment of a leg

PROPOSED allow-list. Nothing else is inherited.

| Variable | Value |
|---|---|
| `PATH` | a fixed value set in the deployment's configuration |
| `HOME`, `USER`, `LOGNAME` | those of the worker user |
| `LANG`, `TERM`, `TMPDIR` | fixed values; `TMPDIR` lies inside the worker zone |
| variables the pack declares for its build | as [03-pack-interface.md](03-pack-interface.md) defines them, if it does |
| per-tool variables | sections 4 to 6 |

## 3. Outcome classes

**Exit codes are never trusted.** The class comes from the vendor signals below and from the artifact check. An exit code is recorded in the `end` event and used for nothing else.

| Class | Meaning | What the runner does ([EVIDENCE.md](../EVIDENCE.md), section 5) | Alert |
|---|---|---|---|
| `OK` | `result.json` validates and its commit exists. Or the leg parked: the runner accepted its `done` with `state: waiting`, which needs no result ([02](02-data-model.md#87-done)) | closes the leg, or parks it | no |
| `QUOTA(resets_at)` | the plan's limit was reached. `resets_at` may be `null` | no new leg for that vendor until the reset plus jitter; the question moves to another family its class allows | if all providers wait |
| `THROTTLE` | a 429-like refusal with quota left | back off for minutes, halve that vendor's sessions, do not resend at once | if it persists |
| `CONTEXT` | the session grew too large for the vendor to accept | a fresh leg from files with a smaller brief | no |
| `AUTH` | the sign-in is lost or the token was rotated | disable the provider; never attempt an automated sign-in | yes |
| `DENIED` | the tool denied a tool call that needed approval | quarantine the adapter | yes |
| `REFUSED` | a model's safeguards refused the work | show the owner, who may reassign the question; never rephrase automatically | yes |
| `HUNG` | no event for a set time | end the process group, snapshot the files, requeue once. Parked legs are exempt | no |
| `NO_ARTIFACT` | the tool ended cleanly and nothing valid was produced | one continuation asking for the result, then requeue | no |
| `ERROR` | anything else | requeue; the same question failing twice is stopped | on the second failure |

### 3.1 Vendor signals per class

`fixture` means that the research holds no signal for this cell: the signal is taken from a recorded stream when it is first seen, and added to the conformance fixtures.

| Class | Claude Code | Codex | Antigravity |
|---|---|---|---|
| `QUOTA` | text `You've hit your session limit · resets 3:45pm` or `You've hit your weekly limit · resets Mon 12:00am`, with Opus and Sonnet variants; a `system/api_retry` event with `error: "rate_limit"` carrying `usage_limit.resets_at` and `rate_limit_type`; a result with `is_error: true` even when `subtype` says `"success"` | text `You've hit your usage limit ... try again at ...` in `turn.failed` or `error`; on the app-server, a failed turn with `codexErrorInfo: "usageLimitExceeded"` and `rateLimitReachedType` in `account/rateLimits/read` | text `Individual quota reached. ... Resets in 81h51m32s.` |
| `THROTTLE` | text `Server is temporarily limiting requests (not your usage limit)`. The tool retries it by itself, so it is a class only when the session ended on it | text `exceeded retry limit, last status: 429 Too Many Requests` | a bare `RESOURCE_EXHAUSTED (code 429)` with quota left, on a small context |
| `CONTEXT` | fixture | fixture | a bare `RESOURCE_EXHAUSTED (code 429)` with quota left, on a large context (reported at about 180k to 240k input tokens [R]) |
| `AUTH` | fixture; `Login expired`, reported by users; a failed sign-in check in `preflight` | fixture; a failed `account/rateLimits/read` for sign-in reasons | fixture; a failed `agy usage --json` for sign-in reasons |
| `DENIED` | a non-empty `permission_denials` in the result | fixture | a soft-denial notice on standard error, with exit code 0 and a normal-looking result |
| `REFUSED` | fixture | fixture | fixture |
| `HUNG` | set by the runner: no raw line for the silence limit | same | same |
| `NO_ARTIFACT` | the tool reported a clean end and `result.json` is missing or invalid, or its commit does not exist | same | same; status `SUCCESS` is not proof |
| `ERROR` | everything else, a `structured_output` that is absent included | `turn.failed` or `error` with a text matched by no rule | status `ERROR`, `INVALID`, `CANCELED` or `INTERRUPTED` not caused by the harness |

### 3.2 Order of evaluation

PROPOSED. The first rule that matches gives the class.

1. `AUTH`, if a sign-in failure is seen.
2. `DENIED`, if any tool call was denied. It outranks `OK`: a denial means the permission settings are not the ones `hx doctor` verified.
3. `OK`, if `result.json` validates and its commit exists, or the leg parked. A limit or throttle seen earlier in the same session is still recorded as a `limit` event and still acts on the provider.
4. `QUOTA`, if the session ended on a plan limit.
5. `CONTEXT`, if the session ended on a bare 429 with quota left and its last `usage` shows more input tokens than the tool's context limit (section 6).
6. `THROTTLE`, if the session ended on a 429-like refusal with quota left.
7. `REFUSED`, if the session ended on a safeguard refusal.
8. `HUNG`, if the runner stopped it for silence.
9. `NO_ARTIFACT`, if the tool reported a clean end.
10. `ERROR`.

Notes:

- Rules 4 to 6 need to know whether quota is left. When the stream does not say, `classify` calls `probe_quota()`. If the probe is also undecided, the class is `QUOTA(null)`, which makes the runner wait and probe again; it is the cautious reading.
- Rule 3 follows D31: the artifact decides, not the tool's last word. A session that handed in a valid result and then ended on a limit is `OK` for the leg, and the limit still closes the provider. Without a valid result, a Claude result with `is_error: true` is never `OK`, whatever `subtype` says (M2-T01).
- The context limit of rule 5 is a setting per tool: 150k input tokens for `agy` (section 6). None is recorded for `claude` and `codex`; there `CONTEXT` rests on a fixture of the vendor's own signal.
- A session stopped by the harness at a ceiling or at a verdict is not `HUNG` and not `ERROR`: the runner closes the leg from files, with the stop reason as the record.
- The silence limit is PROPOSED at 15 minutes without a raw line, and a pack may raise it. It must stay above the longest retry wait the tools are reported to make by themselves (63 to 578 seconds for Codex [R]). Nothing is marked `HUNG` from a clock jump.
- OPEN: `DENIED` quarantines the adapter even when the leg tried something it was never meant to do. The founding issue's table says quarantine; whether to distinguish the two cases is not settled.

## 4. Claude Code (`claude`)

Family: Claude. Class: `private` after the owner's attestation. Work: long builds, combines, the largest-pool lane; Fable models for a few hard legs only.

| Topic | Specification |
|---|---|
| Start | `claude -p "<prompt>" --output-format stream-json --verbose`. `stream-json` needs `--verbose` |
| Permissions | `--permission-mode auto --permission-prompts none`: anything that would prompt is denied and listed in `permission_denials` |
| Session id | `--session-id <uuid>`. PROPOSED: the harness chooses the id at `start`, so `resume` needs no parsing |
| Resume | `--resume <id>` with the message as prompt. `--fork-session` and `--input-format stream-json` exist and are not used |
| Result schema | `--output-format json --json-schema '<schema>'` puts the value in `structured_output`, which can be absent. PROPOSED: legs do not depend on it; the result is `result.json`, handed in with `./ask done`. `hx doctor` uses it for D-15 |
| Sign-in | the plan sign-in of the worker user. Without a browser: `claude setup-token` makes a one-year token for `CLAUDE_CODE_OAUTH_TOKEN`, documented for scripts and CI |
| Environment added | `CLAUDE_CODE_RETRY_WATCHDOG=1`; `CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS=<cap>`; `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS=<cap>`; `CLAUDE_CODE_OAUTH_TOKEN` only if that sign-in is the one used |
| Environment refused | `ANTHROPIC_API_KEY`: when set, it is used instead of the plan and bills an API account |
| Never | `--bare`: it reads only an API key, never the plan sign-in, and is announced as the future default for `-p`. `/feedback`: it sends the conversation, which is then kept 5 years |
| Models | `opus`, `sonnet`, `haiku` and `fable` are documented names. Fable models are capped at half the weekly limit, drawn from the same pool and used up faster |
| Fan-out | 64 running subagents per session by default, set by `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`. PROPOSED: 1 at the start. Running subagents are added to the provider's session count |
| Sessions | start at 1, ceiling 4 |

Details:

- **The watchdog** needs version 2.1.348 or later. With it on, a run waits through a limit and reports it as `system/api_retry`. The cap makes the run fail at once when the reset is further away than the cap, so brief throttles pass and long waits return to the harness (D33). PROPOSED: a cap of 300000 ms.
- **The token**, if used, is read only by the official binary. PROPOSED: it is stored in a file that only the worker user can read and is added to the environment by the launcher on the worker side; it never appears in the ledger, in an event or in a log.
- **The pinned binary must not be in bare mode by default.** `hx doctor` runs the pinned version once and confirms that the plan sign-in was used. If a later version makes `--bare` the default for `-p`, the pin stays.
- PROPOSED: `hx doctor` also refuses a worker user whose Claude Code settings define an API-key helper, since bare mode reads one.
- OPEN: the flag that passes the model name is not recorded in the research. It is taken from the pinned version's help output when the adapter is built.

### 4.1 Reading the stream

| Raw signal | Normalised event |
|---|---|
| `system/api_retry` with `error: "rate_limit"` and `usage_limit.resets_at` (Unix seconds), `rate_limit_type` | `limit` with `what: quota`, the window and the reset time |
| `system/api_retry` with `error: "rate_limit"` and no `usage_limit` | `limit` with `what: unknown` |
| the text `Server is temporarily limiting requests (not your usage limit)` | `limit` with `what: throttle` |
| a limit text (`You've hit your ... limit · resets ...`) | `limit` with `what: quota` and the text in `raw_text`. The reset time in the text is a wall-clock time without a date or zone; it is read as the next such time on the host's clock and confirmed by a probe |
| the result: `subtype`, `is_error`, `permission_denials`, `structured_output` | `end`; one `tool` event with `denied: true` per entry of `permission_denials` |
| token counts | `usage` |
| all other lines | mapped from recorded streams when the adapter is built; the raw line is always kept |

A rate-limited run can report `subtype: "success"` with `is_error: true`. The adapter reads `is_error` and the limit signals, never `subtype` alone.

### 4.2 Reading quota

| Source | Gives | Status |
|---|---|---|
| `system/api_retry` in the stream, watchdog on | the reset time and the type of limit, while a plan limit is being waited on | documented |
| `rate_limit_event` with `rate_limit_info.status`, `resetsAt`, `utilization` | a used fraction during a session | documented for SDK messages |
| status-line JSON `rate_limits.five_hour` and `rate_limits.seven_day`, each with `used_percentage` and `resets_at` | a used fraction and a reset time per window, after the first API response | documented for the status line |
| `claude -p "/usage"` | unknown | not checked |

- VERIFY (M0): D-06. Whether `rate_limit_event` appears in the `claude -p` stream, and whether the status-line limits or `claude -p "/usage"` can be read headless.
- VERIFY (M0): D-07. Whether a run that fails at the watchdog's cap still carries the structured reset time. If not, the reset time comes from the limit text.
- VERIFY (M0): D-16. A used fraction and a future reset time for every window. The windows are in [07-quota.md](07-quota.md), section 2.
- OPEN: no source for the used share of the Fable cap is recorded.
- Until 2027-01-03 16:00 PT usage counts half [V]. Samples taken before then are marked and not used for planning.

### 4.3 Worker zone and permissions

- VERIFY (M0): D-03. The sign-in works, and stays valid, under the worker OS user. A Linux container cannot use sign-ins stored in the macOS Keychain.
- VERIFY (M0): D-05. Which permission settings let a leg build and test in its clone without prompts.
- VERIFY (M0): D-04. The file drop works inside the tool's sandbox.
- VERIFY (M0): D-13. How web search is switched off. Until it is known, this tool gets no `private` leg.
- Claude's documentation says its own Bash sandbox is not a security boundary [V]. The worker zone, not the tool, keeps a leg away from the ledger and the credentials.

## 5. Codex (`codex`)

Family: GPT. Class: `private` after the owner's attestation. Work: deep serial builds, accounts, traces.

| Topic | Specification |
|---|---|
| Start | `codex exec --json --sandbox workspace-write "<prompt>"` |
| Sandbox | the default is read-only, so `--sandbox workspace-write` is always passed, except in a goal started with `hx` (section 11.2). `--full-auto` is no longer supported |
| Project configuration | loads only in trusted projects (`--trust`). PROPOSED: not passed; a leg needs no project configuration |
| Events | JSON lines: `thread.started`, `turn.started`, `turn.completed` (with token usage), `turn.failed`, `item.*`, `error` |
| Last message, schema | `-o <file>` saves the last message; `--output-schema <file>` enforces a schema. PROPOSED: legs do not depend on either; `hx doctor` uses the schema for D-15 |
| Resume | `codex exec resume <SESSION_ID>`, with the id read from the stream of the first run |
| Sign-in | `codex exec` "reuses saved CLI authentication by default". The saved sign-in of the worker user is used as it is |
| Quota | `codex app-server`, between legs only (section 5.2) |
| Never | the cloud mode (`--cloud`, `--env`): it shares the allowance and "may use more". A second machine or a copy of the sign-in file |
| Fan-out | subagents are on by default, with a configurable thread cap |
| Sessions | start at 1, ceiling 2, subagents included |

Details:

- **One sign-in, used serially.** OpenAI's documentation says: "Use one `auth.json` per runner or per serialized workflow stream. Do not share the same file across concurrent jobs or multiple machines", because token refresh rotates [V]. With one Codex leg, the leg and the quota probe use the sign-in one after the other. The probe therefore runs between legs, never during one.
- **The sandbox** was checked once by us with `codex sandbox` in `workspace-write` on macOS (0.177.4, no model call): Unix sockets and localhost connections returned "Operation not permitted", `git add` and `git commit` failed in a linked worktree and in a plain clone, and writing a file into the workspace worked. This is why a leg's channel is a file drop and why the harness makes every commit (D3).
- **A throttle is not resent.** In one report, interrupting and resending earned a new delay [R]. The adapter never interrupts a session to send it again.
- OPEN: founding issue, open question 6. `exec` for legs and the app-server for quota is the settled start. Whether to move to one app-server holding all threads when a second Codex leg is wanted is undecided; the session ceiling of 2 cannot be used until it is.
- VERIFY (M0): D-09. Whether one `codex app-server` can hold several threads with separate working directories and sandboxes.

### 5.1 Reading the stream

| Raw signal | Normalised event |
|---|---|
| `thread.started` | the session id for the handle |
| `turn.completed` with token usage | `usage` |
| `item.*` | `text` or `tool`, mapped from recorded streams when the adapter is built |
| `turn.failed` or `error` with `You've hit your usage limit ... try again at ...` | `limit` with `what: quota` and the text in `raw_text` |
| `turn.failed` or `error` with `exceeded retry limit, last status: 429 Too Many Requests` | `limit` with `what: throttle` |
| end of the process | `end`, an error if the last of `error`, `turn.failed` and `turn.completed` was not `turn.completed`: an `error` before it is a lost connection that the tool got over |

- The `exec` stream was reported to carry no rate-limit fields on version 0.169.1 [R]. This was not re-checked on 0.177.4.
- VERIFY (M0): D-08. Whether `codex exec --json` carries rate-limit fields in the pinned version, and the exit code at a plan limit. The exit code is recorded and still never relied on.

### 5.2 Reading quota

`codex app-server` is a JSON-RPC protocol with threads, turns, approvals and rate limits. The local help labels it experimental.

| Call or message | Gives |
|---|---|
| `account/rateLimits/read` | `usedPercent`, `windowDurationMins`, `resetsAt` (Unix seconds), `rateLimitReachedType` |
| `account/rateLimits/updated` (pushed) | the same values when they change. If the first request of a run is rejected, the pushed event may lack the reset time, and a fresh read returns it [R] |
| a failed turn | `codexErrorInfo: "usageLimitExceeded"` |

- `probe_quota()` starts the app-server, sends `initialize`, waits for the answer, sends `initialized` and one `account/rateLimits/read`, and maps `usedPercent / 100` to `used_fraction`. The app-server's documentation says that it rejects every request before this handshake. Then the adapter closes the server's input and gives it up to 5 seconds (PROPOSED) to end by itself, because it may still have a renewed sign-in to save. It starts no thread and no turn.
- PROPOSED: the adapter never calls `account/rateLimitResetCredit/consume`. Spending an earned reset is the owner's decision.
- At the limit, existing credits can be used automatically [V]. The owner keeps this off and attests it (D-02).

### 5.3 Worker zone and permissions

- VERIFY (M0): D-03. The sign-in works, and stays valid, under the worker OS user.
- VERIFY (M0): D-04. The file drop works through `codex exec`; whether sockets and commits are blocked there as they were in `codex sandbox`.
- VERIFY (M0): D-05. Which settings let a leg build and test in its clone without prompts.
- VERIFY (M0): D-12. The setting that caps subagents. Until it is known, fan-out counts as unknown and the adapter stays at one session.
- VERIFY (M0): D-13. How web search is switched off. Until it is known, this tool gets no `private` leg.

## 6. Antigravity (`agy`)

Family: Gemini. Class: `open` only (D36). Work: accounts of public trees and data, lifts of published pieces onto the best public tree, short contexts. A leg hands back an exact patch and receives no private price ([08](08-privacy-and-release.md), section 3). Gemini CLI stopped serving these plans on 2026-06-18; `agy` is the subscription tool.

| Topic | Specification |
|---|---|
| Start | `agy -p "<prompt>" --output-format stream-json`. Response on standard output, diagnostics on standard error |
| Other flags | `--model <slug>`, `--effort`, `--json-schema`, `--print-timeout 15m` |
| Long session | `--input-format stream-json --output-format stream-json`, one JSON message per line. Not used: a leg is one prompt |
| Resume | `--conversation <id>` |
| Status | one of `SUCCESS`, `ERROR`, `CANCELED`, `INTERRUPTED`, `INVALID`, `WAITING`, `RUNNING` |
| Permissions | allow tools in `~/.gemini/antigravity-cli/settings.json` of the worker user, or pass `--dangerously-skip-permissions` inside the isolated worker zone |
| Quota | `agy usage --json` (section 6.2) |
| Models | every model that `agy models` lists, under the name it gives. Changed on 2026-12-26: hx refused those of other vendors, and a keeper whose owner wanted one could only fail. They have a separate limit [V], which hx does not show: when it is used up, only that model is closed. Certain advanced ones need telemetry on [V]: hx never switches it on |
| Not used | `agy acp`, which serves the Agent Client Protocol over stdio. Never: the separate pilot for use in other apps, which logs prompts and code |
| Sessions | start at 1 with short contexts; ceiling 2 once two processes are shown to stay apart |

Details:

- **The soft denial.** A tool call that needs approval is soft-denied and the run still exits 0, with a notice only on standard error [V]. The adapter reads standard error on every run. A notice gives `DENIED`, whatever the status and the exit code say.
- PROPOSED: the allow-list in the settings file is tried first. `--dangerously-skip-permissions` is used only if no allow-list lets a leg build and test, and only under the worker user.
- **The tool's own sandbox is off by default** and its headless behaviour is not documented on the page read [V]. The worker zone is the only containment.
- **Two processes.** A second `agy` process took over a live conversation of the first (1.5.17). Fixes are listed for 1.5.25 and 1.5.28 and the issue is still open [R]. Until [M2](../milestones/M2.md) shows that two concurrent processes never share a conversation in 20 trials (M2-T04), the adapter stays at one process. `probe_quota()` then runs between legs only.
- PROPOSED: on `resume`, the adapter compares the conversation id in the new stream with the one it asked for. A difference is `ERROR` with an alert, and the leg is replaced from files.
- **Large contexts.** Headless sessions that grew to about 180k to 240k input tokens were rejected with a bare 429 while quota stood at 79 to 100 % [R]. PROPOSED: a ceiling of 150k input tokens per leg, enforced by the runner from `usage` events; the same number separates `CONTEXT` from `THROTTLE` in section 3.2.
- **Hidden quota use.** When a background safety pre-check ran out of its own quota, quota fell about 2.6 times faster on one machine [R]. The quota ledger alerts on a jump in quota used per leg ([07](07-quota.md)).
- `--print-timeout` is a time limit for the whole answer; 0, the tool's default, waits until it is complete (help output of 1.6.4). A leg has `15m`; a session of a goal started with `hx` has none.

### 6.1 Reading the stream

| Raw signal | Normalised event |
|---|---|
| `init` | the session id for the handle: `conversation_id` |
| `step_update` with `step_type: agent_response` | one `text` for the whole step, when it is over |
| any `step_update` that is over and has `usage` | `usage` with `cumulative: false`, for this step alone |
| `step_update` with `step_type: tool` | `tool`: `start` at the first `ACTIVE`, `end` at `DONE` with `ok: true`, or at a failure with `ok: false` |
| the `result` event of a turn, with `status`, and `usage` and `num_turns` (both cumulative) | `text` with its `response`, if no step had words; `usage` with `cumulative: true`, unless it counts nothing; then `end` |
| a soft-denial notice on standard error | `tool` with `denied: true` |
| text `Individual quota reached. ... Resets in 81h51m32s.` | `limit` with `what: quota`; the reset time is computed from the duration and the harness's clock |
| a bare `RESOURCE_EXHAUSTED (code 429)` | `limit` with `what: unknown`; `classify` decides between `QUOTA`, `CONTEXT` and `THROTTLE` with a probe and the last `usage` |
| all other lines | counted, no event |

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
- The shape with `type` in place of `event`, which the made-up fixtures and the stub have, is read as before.
- VERIFY (M0): D-08. The exit code of `agy` at a plan limit.
- VERIFY (M0): D-17. A denied tool call is detected. The exact text of the notice is taken from this check and stored as a fixture.

### 6.2 Reading quota

`agy usage --json` prints each limit, what is left and the reset time, without starting a conversation [V].

- One observed shape (1.5.20, free account) [R]: `command.data.groups[].buckets[]`, each bucket with `id`, `remaining_fraction` and `reset_time`.
- `used_fraction = 1 - remaining_fraction`. Only buckets of the Gemini pool are read.
- VERIFY (M0): D-10. The shape on the paid plan. The redacted output is stored as a fixture and the probe is written against it.
- Purchased credits are spent past the quota only if overages are switched on [V]. The owner keeps them off and attests it (D-02).

### 6.3 Worker zone and permissions

- VERIFY (M0): D-03. The sign-in works, and stays valid, under the worker OS user.
- VERIFY (M0): D-04. The file drop works through `agy`; whether sockets and commits are blocked.
- VERIFY (M0): D-05. Which allow-list lets a leg build and test without prompts.
- VERIFY (M0): D-11. Whether two concurrent processes stay apart. The local help (1.6.3) lists `--no-server`, "Run with an embedded language server instead of attaching to or starting a shared server": test with and without it.
- VERIFY (M0): D-12. The setting that caps subagents.
- VERIFY (M0): D-13. How web search is switched off. An `agy` leg is `open`, so this does not block it; it is recorded for the day the owner clears Google.

## 7. Sessions at the start

| | Sessions at start | Ceiling | Source of the ceiling |
|---|---|---|---|
| Claude | 1 | 4 | one user's log: minutes with a 429 were 0.4 % at 1 to 4 active sessions, 2.2 % at 5 and 14.3 % at 6 or more [R] |
| Codex | 1 | 2, subagents included | reports of account-wide 429s at 2 to 5 streams with quota left [R] |
| Antigravity | 1 | 2, once two processes are shown to stay apart | the conversation hazard [R] |

- No vendor documents an account-level cap. All figures come from user reports.
- The fleet starts with one leg (M1), then one per family with at most two allowed to request the card (D27).
- VERIFY (M0): D-14. The real ceiling per provider: raise by one a day while the throttle rate stays near zero. It needs days of real legs and does not block M1.
- How sessions are halved on a throttle and raised again is in [07-quota.md](07-quota.md), section 6.

## 8. Pinning and the conformance suite

**Pinning.** For each tool the deployment's configuration records the path of the binary, its version and the hash of the binary (PROPOSED fields: `path`, `version`, `sha256`). `preflight` compares all three before every leg.

| Event | Effect |
|---|---|
| the version or the hash differs from the pin | the adapter goes into quarantine and an alert is sent; running legs of that tool are left to end |
| the owner changes a pin | the adapter stays in quarantine until both layers below pass for the new version |
| `hx doctor` passes for the pinned version | quarantine ends |

OPEN: how each tool's self-update is switched off is not recorded in the research. Until it is, the version check before every leg is the only guard.

**The conformance suite** gates an adapter. It has two layers.

| Layer | Runs in | Needs | Checks |
|---|---|---|---|
| replay | `hx test`, at every supervisor start | fixtures only; no network, no model | every recorded stream gives the expected normalised events and the expected class |
| live | `hx doctor`, at every supervisor start and after any version change | the tool, the sign-in and a few very small calls, with the owner's consent | items D-03 to D-18 for that tool |

An adapter that fails either layer receives no work. The other families go on.

The replay layer must hold at least these fixtures, per tool where the tool has the signal ([M2](../milestones/M2.md), M2-T01):

| Fixture | Expected class |
|---|---|
| a session that ends with a valid result | `OK` |
| a session that ends after an accepted `done` with `state: waiting` | `OK` |
| each plan-limit text and event of section 3.1, with a reset time | `QUOTA(resets_at)` |
| a plan limit with no reset time | `QUOTA(null)` |
| each throttle text of section 3.1 | `THROTTLE` |
| a Claude result with `is_error: true` and `subtype: "success"`, and no valid result | `QUOTA`, never `OK` |
| a soft-denied `agy` run that exits 0 | `DENIED` |
| a Claude result with `permission_denials` | `DENIED` |
| a bare 429 on a large `agy` context, quota left | `CONTEXT` |
| a clean end with no `result.json` | `NO_ARTIFACT` |
| a session with no output for the silence limit | `HUNG` |
| a session ended by the harness's own stop | no failure class |

Fixtures built from documented texts are marked `documented`; fixtures recorded from a real session are marked `recorded` with the tool version. The two other origins, `reported` and `invented`, are defined in [fixtures/README.md](../../fixtures/README.md). A `documented` fixture is replaced when the real signal is first seen. A plan is never used up on purpose to see its limit.

## 9. The stub tool

Tests start no vendor tool. A stub replays recorded vendor streams, so that the runner, the adapters' parsers, parking, pacing and every row of the first-night table can be tested on the toy pack ([M1](../milestones/M1.md)).

PROPOSED design:

- The stub is an executable started exactly as a vendor tool is: as the worker user, in a clone, in its own process group, with the allow-listed environment.
- It reads one scenario file and plays its steps. A scenario names the tool it imitates, and the adapter of that tool parses its output. The parser under test is the real one.
- It can do what a leg does through files: edit the clone, call `./ask`, write `result.json`.

```jsonc
{
  "v": 1,
  "imitates": "claude",
  "tool_version": "2.1.358",
  "origin": "documented",                       // or "recorded"
  "quota": [{"window": "week", "used_fraction": 0.31, "resets_at": "+96h"}],
  "steps": [
    {"after_ms": 0,      "stdout": "<one raw line of the vendor stream>"},
    {"after_ms": 50,     "patch": "change.diff"},
    {"after_ms": 0,      "ask": {"verb": "measure", "kind": "candidate"}},
    {"after_ms": 0,      "write": {"path": "result.json", "from": "result.valid.json"}},
    {"after_ms": 0,      "ask": {"verb": "done", "state": "finished"}},
    {"after_ms": 0,      "stderr": "<one line>"},
    {"after_ms": 900000, "stdout": "<a line that comes too late>"}
  ],
  "exit_code": 0,
  "expect": {"class": "OK"}
}
```

| Field | Meaning |
|---|---|
| `quota` | what `probe_quota()` returns for this scenario; `+96h` is relative to the test's clock |
| `steps[].after_ms` | delay before the step, on the test's clock, which a test may speed up |
| `stdout`, `stderr` | one raw line, written as it is |
| `patch`, `write` | change files in the clone |
| `ask` | call `./ask` with these fields and wait for the first answer |
| `exit_code` | how the stub ends. A scenario may also end on a signal, or never end |
| `expect` | the class, and the reset time if any, that `classify` must return |

Scenarios needed by the first-night tests: a plan limit with a reset time; a plan limit without one; a session that stays silent; a session that always fails; a clean exit with nothing produced; a leg that parks on a job and is resumed with the verdict; a normal leg that measures and closes its question.

Rules:

- The stub never contacts a network.
- As `codex app-server` it answers every request before `initialize` and `initialized` with an error, as the real one is documented to do.
- Streams recorded from real sessions contain the text of the work. A recorded stream enters this public repository only after redaction, as [fixtures/README.md](../../fixtures/README.md) says; unredacted streams stay in the private pack repository.
- The stub is never the answer to a failing live check. It tests the harness, not the vendors.

## 10. What is still to verify

| Doctor item | Tools | Section here |
|---|---|---|
| D-01, D-02 | all (owner) | [07](07-quota.md), [08](08-privacy-and-release.md), [09](09-owner-controls.md) |
| D-03 | each | 4.3, 5.3, 6.3 |
| D-04 | each | 4.3, 5.3, 6.3 |
| D-05 | each | 4.3, 5.3, 6.3 |
| D-06, D-07 | `claude` | 4.2 |
| D-08 | `codex`, `agy` | 5.1, 6.1 |
| D-09 | `codex` | 5 |
| D-10, D-11 | `agy` | 6.2, 6.3 |
| D-12 | `codex`, `agy` | 5.3, 6.3 |
| D-13 | each | 4.3, 5.3, 6.3 |
| D-14 | each | 7 |
| D-15 to D-18 | each | 2.1, 8 |

When an item is answered, the `VERIFY (M0):` line that names it is replaced by the fact, with the tool version it was seen on.

## 11. A goal started with `hx`

The owner asked for a personal alpha made of basic primitives: one person, one Mac, the owner's own accounts (decisions of 2026-12-25). This section departs from D2, D54 and D58 for such a goal, and only for it.

| Decision | What changes | Why |
|---|---|---|
| D2 | the agents run under the owner's own macOS user, not a worker user, and with full access (11.1) | the owner's choice (2026-12-26). A second user needs new sign-ins and new tool installs, for a tool that one person uses on their own Mac |
| D54, D58 | the network is open to agents, and to the programs of instruments and what they start | what an agent may reach outside is words from the owner to the keeper. hx has no feature for it and must not be in the way |

### 11.1 Full access

"No protection please, yolo mode by default, full disk access for everybody" (the owner, 2026-12-26). hx puts nothing around an agent or a program of an instrument, and each tool runs with its own checks off. They can read and change whatever the owner's user can: the project, hx's records, the other accounts, the rest of the Mac. The network is open. The screen where accounts are connected says so.

- What keeps the owner's project as it is, is the way of working and no lock: each task has its own copy, and hx itself writes to the project only when the keeper gives a version ([03](03-pack-interface.md#131-versions)).
- There is no setting for it. An owner who wants an agent to stay away from something says it to the keeper.
- macOS has its own lock on some folders, such as those of Mail and Messages. The owner opens it for their terminal in the system settings (Full Disk Access). hx cannot, and does not ask. Whether what hx starts then has it too was not tried.

### 11.2 The tools

| | Setting |
|---|---|
| all | `HOME`, `USER` and `LANG` are the owner's; `PATH` is the owner's plus `~/.local/bin`, `~/.cargo/bin` and `/opt/homebrew/bin`; `TMPDIR` is the user's own temporary folder. API-key names stay refused |
| all | the version is read before each session and noted. It is not pinned and needs no `hx doctor`: these tools update themselves (departs from section 8) |
| all | web search is on. Whether paid usage is off is read from the vendor where it says so (11.4) |
| all | for an account that is the sign-in of this Mac no account folder is named at all: `CLAUDE_CONFIG_DIR=~/.claude` is not the same as leaving it unset |
| all | an effort that is named goes to the tool as it is: `--effort X` for Claude and Antigravity, `-c model_reasoning_effort="X"` for Codex |
| Claude | `CLAUDE_CONFIG_DIR` = the account's folder. `--permission-mode bypassPermissions` in place of `auto` (`full_access`) |
| Codex | `CODEX_HOME` = the account's folder. `--dangerously-bypass-approvals-and-sandbox --skip-git-repo-check` in place of `--sandbox workspace-write` (`full_access`) |
| Antigravity | `HOME` = the account's folder and `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`, a variable seen only in user reports and in the binary; `CARGO_HOME`, `RUSTUP_HOME` and `GIT_CONFIG_GLOBAL` point to the real home. `--no-server`, `--dangerously-skip-permissions`, no `--print-timeout` |

### 11.3 How a session ended

`how_it_ended` in `hx-adapters/src/accounts.rs` takes the place of `classify`, whose rule 2 lets one refused tool call hide a limit. There is no `result.json` to wait for. The first rule that matches:

1. `SignedOut`, if a sign-in error is seen.
2. `Limit`, if a plan limit comes after the model's last text, with the latest reset time. A time that the tool sent as data goes before one read from its words. A limit that the session waited out is not its end.
3. `Throttle`, if another refusal of the 429 kind comes there.
4. `Ended`, if the exit code is 0 and the last `end` is no error.
5. `Failed`, with the tool's own last error, or its last line on standard error.

The lines of standard error have no place in the stream. In a session that answered and ended well, a sign-in error, and a throttle on standard error, are something the tool got over. A plan limit is believed even there. A line that says that a token has expired is no sign-out for Codex: it gets a new one by itself.

### 11.4 The limits and paid usage

Seen with the real tools in the night of 2026-12-26. After a session that ended by itself, and before a start when the last reading is old, hx asks the tool about its limits. That costs no tokens.

| | Asked with | Paid usage is on when |
|---|---|---|
| Claude | `claude -p "/usage" --output-format stream-json --verbose`, field `usage_report.rate_limits`. A limit with a `scope` is for one model and does not count for the account | `extra_usage.is_enabled` |
| Codex | `account/rateLimits/read` of its app server | `credits.hasCredits` |
| Antigravity | `agy usage --json` | it does not say |

hx starts no session on an account whose vendor says that usage beyond the plan is billed, and asks again until it is off. This is how the promise "no paid usage" is kept: read, not asked. An answer that cannot be read stops nothing. `agy login --status` prints the owner's address: hx shows it to the owner and stores it nowhere ([13](13-account-pools-and-routing.md), section 9).

## 12. What a session does

`Activity` in `hx-adapters/src/activity.rs` reads the raw stream while it grows, so that a window can show the owner what the model does. It takes one line at a time and has no clock, file or network. It decides nothing: how a session ended comes from the normalised stream (2.4, 11.3).

- `steps`: the model's words, commands with their output, files read, changed and written, and any other tool with its name and the one argument that says most. A step is `Running`, `Done` or `Failed`. Steps are only appended; one that is there keeps its place and changes its content and state. Thinking is no step.
- What a tool does not say stays open: Codex and Antigravity do not say how a file was changed. A file that Codex deleted is the tool `Deleted` with its path. For Claude the change is that of the request, until the tool answers with the lines around it.
- `tokens`: `new` is input that did not come from the cache, what was written to the cache, and output; `cached` is what was read from it. Claude repeats the usage of a message on each of its lines: it counts once. The total in the last line of Claude or Antigravity takes the place of the sum, unless it is zero.
- The lines of a helper that Claude started (`parent_tool_use_id`) are left out.
- A text, an output or a change is cut to its first 64 KiB, so that a window that is open for days stays small.
- A line that is no JSON or that no rule knows changes nothing.
