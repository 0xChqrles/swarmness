# Fixtures

This file specifies the recorded and constructed data that the tests replay: vendor streams per tool and outcome class, null trials, a public-list fixture and canary strings, with their formats, and what must never be stored here. It elaborates sections 6, 13 and 14 (M0 to M3) of the [founding issue](../docs/FOUNDING_ISSUE.md) and sections 4 and 5 of the [evidence appendix](../docs/EVIDENCE.md).

The founding issue names what is needed. The file layout and formats below are **PROPOSED**.

## 1. Two places, one format

| | This folder, public | `fixtures/` in the private pack repository |
|---|---|---|
| Holds | vendor streams after redaction, or typed from documentation; synthetic trials; an invented public list; canary strings | the stored trials, the null runs and the public submission list of the first real problem |
| Used by | every automated test of the core | M0-T10, M0-T11, M3-T01, M3-T02 |
| Made by | tasks M0-02, M0-03, M1-04, M2-01 | **task M0-01, the first of all** |

**Real problem data never enters this repository:** no trial, price, score, tree, note or submission list of a real benchmark, not even rounded or renamed. A test that needs it receives the pack's path from outside and reports `not run` without it.

Both places use the same formats and the same loader, so a test does not know which it reads.

## 2. Layout

```
fixtures/
  streams/<tool>/<case>/      tool: claude | codex | agy
    case.json                 what it is, and what must come out
    stdout.jsonl              the tool's standard output, one line per line
    stderr.txt
  scenarios/<name>.json       what the stub tool plays
  quota/<provider>/<case>/    answers of the quota sources
    case.json  answer.json
  trials/<set>/
    set.json  jobs.jsonl  trials.jsonl
  public-list/<case>/
    01.json  02.json ...      successive answers of `official read`
    trees/<tree>/             invented sources, where a test needs them
  canaries.json
```

`.gitignore` excludes streams, logs and ledgers elsewhere and makes an exception for this folder. The exception is not a check: read what you commit.

## 3. Vendor streams

### 3.1 `case.json`

```json
{
  "v": 1,
  "tool": "claude",
  "tool_version": "2.1.358",
  "case": "quota-weekly-reported-success",
  "origin": "documented",
  "origin_note": "limit text and traps from docs/EVIDENCE.md, section 4.1; the shape of the line is ours",
  "exit": {"code": 1, "signal": null},
  "expect": {"class": "QUOTA", "resets_at": "2027-01-11T08:00:00Z", "provider_state": "closed"},
  "writes": []
}
```

| Field | Meaning |
|---|---|
| `origin` | `recorded`: a real run, redacted. `documented`: typed from a documented text or field. `reported`: typed from a user report. `invented`: a placeholder |
| `origin_note` | where the text comes from, and which part is ours |
| `exit` | exit code or signal. `null` where nobody knows it: the exit codes of `codex` and `agy` at a plan limit are unknown (D-08) |
| `expect` | the class that `classify` must return, with its reset time if it has one |
| `writes` | files the stub puts into its working directory before it ends, for example a valid `result.json` |

- Where a line's exact shape has not been seen, `origin` is not `recorded` and `origin_note` says which part is ours. A constructed line is **not evidence** of how the tool behaves.
- Replace a constructed case with a recorded one as soon as `hx doctor` or a real leg yields it. Keep both if they differ.
- One case, one behaviour. When a tool's pinned version changes, add cases; do not overwrite those of the old version.

### 3.2 Scenarios for the stub tool

A stream case says what a tool printed. A **scenario** says what a whole leg does over time: print lines after a delay, change files, call `./ask`, stay silent, ignore a stop. Its format is in [06-adapters.md](../docs/spec/06-adapters.md), section 9. The first-night table (M1-T01) needs at least one scenario for each of rows a to j, one that parks on a job and is resumed, and one normal leg.

### 3.3 The cases needed

One row is one class of `classify` ([06-adapters.md](../docs/spec/06-adapters.md)). Texts in quotation marks are those of [EVIDENCE.md](../docs/EVIDENCE.md), section 4.

| Class | `claude` | `codex` | `agy` |
|---|---|---|---|
| `OK` | a finished run with a valid result | the same | the same, `SUCCESS` |
| `QUOTA` | "You've hit your session limit · resets 3:45pm"; "You've hit your weekly limit · resets Mon 12:00am"; the Opus and Sonnet variants; `system/api_retry` with `usage_limit.resets_at`; a limit without a reset time | "You've hit your usage limit ... try again at ..." in `turn.failed` and in `error` | "Individual quota reached. ... Resets in 81h51m32s." |
| `THROTTLE` | "Server is temporarily limiting requests (not your usage limit)" | "exceeded retry limit, last status: 429 Too Many Requests" | a bare `RESOURCE_EXHAUSTED (code 429)` on a small context |
| `CONTEXT` | a request rejected as too large | the same | a bare 429 on a context of about 180k to 240k tokens, quota left |
| `AUTH` | sign-in missing or expired | the same, after a token rotation | the same |
| `DENIED` | a result with entries in `permission_denials` | a command refused by the sandbox or approval rule | a soft-denied tool call: exit code 0, the notice only on standard error |
| `REFUSED` | a refusal by the model's safeguards | the same | the same |
| `HUNG` | a scenario that goes silent; there is nothing in the stream itself | the same | the same |
| `NO_ARTIFACT` | a clean end, no `result.json` | the same | the same |
| `ERROR` | an unknown failure | `turn.failed` with another text | status `ERROR` |

Further cases that must exist:

| Case | Expected |
|---|---|
| Claude result with `is_error: true` and `subtype: "success"` | `QUOTA`, never `OK` |
| valid result file, non-zero exit code, no denied call | `OK`, if the commit exists: the file and the commit decide (D31) |
| exit code 0, invalid `result.json` | `NO_ARTIFACT` |
| Claude ended by SIGTERM, exit code 143, no result line | the class belongs to who ended it; never `OK` |
| a line that is not JSON in the middle of a stream | counted, skipped, no crash |
| a limit text **quoted by the agent** in its own answer | not a limit |

OPEN: no source gives the text of a `CONTEXT` error for `claude` and `codex`, of an `AUTH` error or of a `REFUSED` answer for any of the three. Use a placeholder line with `"origin": "invented"` until a real one is recorded. An invented text proves only that the class is handled, not that it is recognised.

### 3.4 Quota sources

`case.json` as above, with `expect` holding the samples to be stored: `[{"window":"week","used":0.42,"resets_at":"..."}]`.

| Provider | Case |
|---|---|
| `claude` | `system/api_retry` with `usage_limit.resets_at` and `rate_limit_type`; status-line JSON with `rate_limits.five_hour` and `rate_limits.seven_day` |
| `codex` | an answer to `account/rateLimits/read` with `usedPercent`, `windowDurationMins`, `resetsAt`, `rateLimitReachedType` |
| `agy` | `agy usage --json`: the shape seen on 1.5.20, then that of the paid plan (D-10) |
| all | an unreadable answer; a reset time in the past; a window missing |

### 3.5 Redaction

A recorded stream is private until it has been redacted **and read by a person**. Before it is committed:

1. record it on a harmless toy prompt, never on a private question;
2. replace account names, e-mail addresses, organisation, session, conversation and request ids, host names, user names and paths with fixed stand-ins of the same form (`user@example.invalid`, `/work/clone`);
3. drop any header or field that holds a token, and any text of the model that the case does not need;
4. keep limit texts, field names, types, order and status values exactly;
5. run the canary scan of section 6 and a search for the machine's real user name, host name and home path;
6. set `origin` to `recorded`, with the tool version.

If a stream cannot be redacted without changing what it shows, it stays in the private repository.

## 4. Trials

### 4.1 `set.json`

```json
{"v":1,"set":"toy-null-20","kind":"null","unit":"unit","synthetic":true,"evaluator_id":"toy","protocol":"4 rounds, palindromic, one lead-in","jobs":20,"trials":260,"note":"generated by the toy pack, seed 0"}
```

`kind` is `null` (byte-identical arms), `candidates` or `mixed`.

### 4.2 `jobs.jsonl` and `trials.jsonl`

```json
{"job":"j31","at":"2027-01-10T21:14:03Z","arms":[{"name":"a","role":"base","artifact":"11aa"},{"name":"b","role":"copy","artifact":"11aa"},{"name":"c","role":"candidate","artifact":"11aa"}],"fault":null}
{"job":"j31","index":1,"arm":"a","artifact":"11aa","lead_in":false,"score":1499.87725,"process_age_s":5.0,"setup_s":1.0,"path":"base","source_line":"trials.log:118"}
```

- The first line is one of `jobs.jsonl`, the second one of `trials.jsonl`. Field names are those of [02-data-model.md](../docs/spec/02-data-model.md#55-measuring).
- For old records, everything except `job`, `arm` and `score` may be `null`. Unknown stays `null`: no value is filled in from memory.
- `artifact` is the binary's hash if it was recorded. Only arms with **equal known hashes** count as byte-identical in M0-T10. Equal names or notes are not enough.
- `source_line` points to where an old record came from. It is required in the private repository, and a row without it is dropped with a count.
- PROPOSED: old trials enter a ledger, if at all, under an own protocol version, so that they never mix with the null history of the present protocol.

### 4.3 Sets needed

| Set | Where | For |
|---|---|---|
| `toy-null-20`: 20 jobs of three identical arms | here, generated | the machinery of M0-T01 and M0-T10 |
| `toy-mixed`: some hundreds of jobs with known gains, some void | here, generated | judge, rebuild, `runs` |
| `toy-drift`: ten copies whose mean is beyond two standard errors; ten whose spread is over 1.5 times the plan | here, constructed | the freeze of D21, M1-T01q |
| stored trials and null runs of the first problem | private | M0-T10, planning values |

Generated sets carry the command and seed that made them, so that they can be made again and compared.

## 5. The public list

Each file is one full answer of `official read` ([03-pack-interface.md](../docs/spec/03-pack-interface.md#54-official)). The files of a case are played in order, at the times the test sets.

| Case | What changes from file to file | For |
|---|---|---|
| `new-item` | a new item with a stated mechanism appears | the `lift` question within 5 minutes, M2-T05 |
| `no-mechanism` | a new item without one | no `lift` by rule |
| `bar-moves` | the bar rises; then the step changes | the next chance uses the new values, M3-T04 |
| `copied` | a rival's item carries a released piece | copy statistics |
| `lost-reply` | our tree's hash appears although the reply was lost | `unknown` becomes `accepted`, M3-T04 |
| `hostile-text` | a mechanism text that contains orders to the reader | stored as data; no behaviour changes |
| `panel` | five trees of two lineages with several scores each, one of a third lineage without scores | the machinery of M0-T11 |

All names, trees, scores and texts are invented. The recorded history of the first problem has the same format and lives in the private repository, where M3-T02 replays it.

## 6. Canary strings

A canary is an invented string that must never appear in an export (M3-T03) or in a brief above a vendor's clearance (M2-T03).

```json
{"v":1,"canaries":[
  {"id":"k1","text":"canary-7QF2-private-price","plant_in":"claim","class":"private"},
  {"id":"k2","text":"canary-M8XD-dead-end","plant_in":"closure","class":"private"},
  {"id":"k3","text":"canary-T4RW-note","plant_in":"note","class":"private"},
  {"id":"k4","text":"canary-B9LP-path","plant_in":"path","class":"private"},
  {"id":"k5","text":"canary-H3VC-sealed","plant_in":"claim","class":"sealed"},
  {"id":"k6","text":"canary-Z6NJ-comment","plant_in":"source_comment","class":"private"}]}
```

- `plant_in` says where the test puts it: `claim`, `closure`, `note`, `path` (a file or directory name), `source_comment` or `commit_message`.
- The scan also finds a canary in another case, split over a line break, or with its hyphens replaced by underscores.
- A canary is unique, and never a real private string. A real one would make this file the leak.
- The strings above may appear in this folder and in the tests, nowhere else in the repository.

## 7. The loader

Part of M0-01. For each folder it:

1. reads every file, checks it against the format, and **fails on a malformed row**, naming file and line;
2. prints counts: cases per tool and class, jobs, trials, byte-identical pairs, public items, rows dropped for a missing source line;
3. exits 0 only if everything loaded;
4. never writes to the ledger. Loading trials into one is a separate, explicit step.

`hx test` runs it on this folder at every change, and lists the classes of section 3.3 that have no case, or only an invented one.

## 8. Before you commit a fixture

- Is every value in it invented, synthetic, documented or redacted?
- Does `case.json` say which?
- Would it still be harmless if a rival, a vendor or the account's owner read it?
- Have you read the staged diff, not only the file names?
