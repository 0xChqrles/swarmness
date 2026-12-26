# 02. Data model

This file specifies everything the harness stores or exchanges as data: the event log, the blob store, the SQLite view, the life of each record, the files a leg leaves behind, and the messages of the file drop. It elaborates section 6 of the [founding issue](../FOUNDING_ISSUE.md) (decisions D7 to D11), D3 and D31, and section 11 of the [evidence appendix](../EVIDENCE.md). Who may write what is in [01-architecture.md](01-architecture.md); the rules that decide a verdict are in [04-measuring-service.md](04-measuring-service.md).

The founding issue fixes the records and their main fields. The exact field names, event names, column types and id formats below are **PROPOSED** as a whole. The founding issue's own names are kept wherever it gives one. Single choices that go further are marked where they stand.

## 1. The stores

| Store | What it is | Truth or copy |
|---|---|---|
| `ledger/events.jsonl` | one JSON object per line, append-only | truth |
| `ledger/blobs/` | files named by the SHA-256 of their content | truth |
| `source.git` | public trees, bases, snapshots | truth for source |
| `ledger/view.sqlite` | tables derived from the events | a copy, may be deleted at any time |
| `legs/<leg-id>/`, clones, `inbox/`, `outbox/` | working files | copies: what matters is in the ledger |

The harness repository is public and holds no problem data. Each pack and its ledger live in a private repository.

## 2. Common conventions

**Identifiers.** A letter and a counter, assigned by the ledger, never reused.

| Prefix | Record | Prefix | Record |
|---|---|---|---|
| `q12` | question | `c88` | claim |
| `l7` | leg | `p3` | piece |
| `j31` | job | `b5` | base |
| `t410` | trial | `x9` | calibration |
| `s14` | series (section 3.4) | `u61` | public item |
| `v20` | verdict | `r2` | release |

A record's id is unique within one ledger. A file-drop request id (`7f3a`) is chosen by `./ask` and is unique within one leg only.

**Hashes.** Lower-case hexadecimal SHA-256 for files and artifacts, full length in the ledger. Git commits keep git's own hash. The examples below shorten both.

**Artifact hash.** The whole build output counts, not the first part of a file: SHA-256 over the sorted list of `relative path, executable bit, SHA-256 of content`.

**Times.** Stamped by the harness, UTC, ISO 8601 with milliseconds. An agent's own statement of a time is never stored as one.

**Classes.** `open`, `private` or `sealed`. A `sealed` record names the one family that may see it in `sealed_to`. A derived record takes the strictest class of its sources ([08](08-privacy-and-release.md)). Every measurement is at least `private` (D35).

**Families.** `claude`, `gpt`, `gemini`. **Providers.** The same three plans as the runner paces them: `claude`, `codex`, `agy`.

**Unknown is `null`, never a guess and never 0.** A missing temperature stays missing.

## 3. Shapes used in several places

### 3.1 The arms of a job

```json
[{"name":"a","role":"base","artifact":"11aa"},{"name":"b","role":"copy","artifact":"11aa"},{"name":"c","role":"candidate","artifact":"77cc"}]
```

`role` is `base`, `copy`, `candidate`, `ceiling`, `trace` or `panel`. The pack's `run` sees only the neutral name, never the role.

### 3.2 The order of a job

A list of arm names in the order of execution. The lead-in run comes first and is marked by `lead_in` on its trial: `["a","a","b","c","c","b","a","a","b","c","c","b","a"]` is one lead-in and four rounds in palindromic order.

### 3.3 The plan of a verdict

The numbers the judge used, stored with every verdict so that it can be computed again:

```json
{"looks":[2,4,8],"accept_se":2.0,"worse_se":2.0,"job_error":0.25,"job_error_source":"planned","null_jobs":7,"spread_provisional":true,"smallest_gain":0.3,"blind_spot":null}
```

`job_error` is the standard deviation of copy-minus-base, one value per job (D21). `job_error_source` is `planned` or `history`. Section 8 of the founding issue gives the values; [04](04-measuring-service.md) says when they change.

### 3.4 The series

D22 looks after 2, 4 and 8 jobs, so several jobs belong to one candidate. The founding issue has no name for that group. PROPOSED: a **series** is all jobs of one build against one base, on one evaluator, under one protocol version. A verdict belongs to a series. A candidate measured again on fresh jobs, because it was picked as the best of several, gets a new series.

## 4. Append, update, rebuild

**The rule: append the event, then update the view; rebuild the view on any mismatch.**

To record one change, the ledger:

1. writes every blob the event refers to, by temporary name, flush, rename;
2. appends one line, ending in a newline, to `events.jsonl` and flushes it to disk. **From here the change has happened;**
3. applies the event to the view in one transaction, which also stores the event's `seq` and the hash of its line in `meta`.

Rules:

- Nothing outside the ledger acts on a change (starts a job, answers a leg) before step 2 is done.
- An event is never edited or deleted. A wrong record is corrected by a later event.
- Applying an event is a pure function of the view's state and the event: no clock, no random number, no file outside the blob store.
- A change that needs two events must be safe if only the first was written. Otherwise it is one event.

**At start, and in the consistency check:**

| Found | Action |
|---|---|
| the last line has no newline or is not valid JSON | move the fragment to `ledger/torn/<time>`, cut it from the log, append `ledger.repaired`. Its change never happened |
| any earlier line is invalid, or `seq` has a gap or a repeat | stop with an alert. Never repair by guessing |
| `meta.last_seq` is behind the log | apply the missing events |
| `meta.last_seq` is ahead, its line hash differs, or the schema version differs | delete the view and rebuild it from the first event |
| an event names a blob that is absent, or whose content does not match its name | alert; the records that need it are unusable, the rest of the ledger works |

**A rebuild gives identical verdicts** (M0-T08). It copies verdicts from their events, then runs the judge again over the stored trials and plan of each. A difference is an alert, not a silent update: it means that the judge or a trial changed. The test compares an export of all tables, sorted by id, byte for byte.

## 5. The event log

### 5.1 The envelope

```json
{"v":1,"seq":1042,"ts":"2027-01-10T21:14:03.120Z","type":"job.changed","by":"bench","data":{"id":"j31","state":"running"}}
```

| Field | Meaning |
|---|---|
| `v` | version of the event format |
| `seq` | 1, 2, 3, ... without gaps |
| `ts` | time stamped by the ledger when it appends |
| `type` | one of the types below |
| `by` | the part that wrote it: `supervisor`, `bench`, `runner`, `watcher`, `release` or `owner` |
| `data` | the fields below |

- Unknown fields are kept and ignored. An unknown `type` stops the rebuild with an alert.
- A line stays small. PROPOSED: a value longer than 4 kB goes into a blob, and the event holds its hash.
- The examples show `type`, `by` and `data` only.

### 5.2 Ledger, supervisor and owner

| Type | Required | Optional |
|---|---|---|
| `ledger.opened` | `pack`, `schema` | `note` |
| `ledger.repaired` | `fragment` (blob), `bytes` | |
| `supervisor.started` | `run`, `program` | `previous_end` (`clean`, `unclean`), `settings` (blob: the deployment's configuration, without secrets) |
| `supervisor.stopped` | `run`, `reason` (`stop`, `signal`) | |
| `clock.jumped` | `seconds` | `cause` |
| `pack.loaded` | `pack_hash`, `protocol_version`, `config` (blob) | `previous_protocol` |
| `control.changed` | `control` (`pause`, `drain`, `stop`, `lease`), `value` | `until`, `provider`, `reason` |
| `attest.recorded` | `provider`, `subject` (`plan_tier`, `account_verified`, `training_switch`, `overflow`, `api_credits`, `clearance`), `value` | `note` |
| `class.lowered` | `record`, `from`, `to`, `reason` | |
| `doctor.recorded` | `item`, `tool`, `answer` (`yes`, `no`, `unknown`), `checked_by` (`program`, `owner`) | `tool_version`, `value`, `evidence` (blob) |
| `alert.sent` | `code`, `text`, `delivered` | `record` |
| `heartbeat.sent` | `delivered` | |

```json
{"type":"ledger.opened","by":"supervisor","data":{"pack":"toy","schema":1}}
{"type":"ledger.repaired","by":"supervisor","data":{"fragment":"e3b0","bytes":212}}
{"type":"supervisor.started","by":"supervisor","data":{"run":"2027-01-10-3","program":"51d0","previous_end":"unclean"}}
{"type":"supervisor.stopped","by":"supervisor","data":{"run":"2027-01-10-3","reason":"stop"}}
{"type":"clock.jumped","by":"supervisor","data":{"seconds":5400,"cause":"host_sleep"}}
{"type":"pack.loaded","by":"bench","data":{"pack_hash":"90ab","protocol_version":1,"config":"4c1e"}}
{"type":"control.changed","by":"owner","data":{"control":"lease","value":"on","until":"2027-01-11T21:00:00.000Z"}}
{"type":"attest.recorded","by":"owner","data":{"provider":"codex","subject":"overflow","value":"off"}}
{"type":"class.lowered","by":"owner","data":{"record":"c88","from":"private","to":"open","reason":"now public"}}
{"type":"doctor.recorded","by":"supervisor","data":{"item":"D-10","tool":"agy","tool_version":"1.6.3","answer":"yes","checked_by":"program","evidence":"77f0"}}
{"type":"alert.sent","by":"supervisor","data":{"code":"evaluator_held","text":"held by another user for 60 minutes","delivered":true}}
{"type":"heartbeat.sent","by":"supervisor","data":{"delivered":true}}
```

- The time of an attestation is the event's `ts`. No event holds an account name.
- In `control.changed`, `value` is `on` or `off`. `hx resume` writes `off` for the pause or drain it ends; `provider` is set when the pause concerns one vendor.
- `settings` keeps the reserve, the burst, the caps and the fleet size that were in force, so that a changed value can be found later ([07](07-quota.md)).

### 5.3 Questions

| Type | Required | Optional |
|---|---|---|
| `question.created` | `id`, `kind` (`account`, `build`, `lift`, `combine`), `statement`, `class`, `origin` (`account`, `watcher`, `reopen`, `owner`, `scheduler`), `card_allowance` | `pool`, `price` (claim id), `target` (in units), `sealed_to`, `sources` (record ids), `base` |
| `question.changed` | `id`, and at least one optional field | `state`, `answer`, `reason`, `pinned`, `price`, `target`, `failures` |

```json
{"type":"question.created","by":"runner","data":{"id":"q12","kind":"build","statement":"Capture at least 1.0 of the 3.1 units measured on pool P","pool":"P","price":"c88","target":1.0,"class":"private","card_allowance":3,"origin":"account","sources":["c71","l5"],"base":"b5"}}
{"type":"question.changed","by":"runner","data":{"id":"q12","state":"closed","answer":"decisive","reason":"v20"}}
```

### 5.4 Legs, snapshots and requests

| Type | Required | Optional |
|---|---|---|
| `leg.started` | `id`, `question`, `family`, `provider`, `model`, `tool_version`, `base`, `commit`, `brief` (blob), `quota_before` | `succeeds` (leg id), `session`, `ceiling_minutes`, `rule` (the scheduling rule that chose the question, 1 to 6, or `pin`) |
| `start.refused` | `provider`, `reason` (a code of [07](07-quota.md#8-the-checks-before-a-leg-starts)) | `question`, `detail` |
| `leg.changed` | `id`, `state` (`running`, `waiting`) | `waiting_for` (job ids), `session` |
| `leg.ended` | `id`, `state` (`closed`, `lost`), `end_class` | `result` (blob), `commit`, `tokens`, `agent_seconds`, `quota_after`, `resets_at`, `stream` (blob), `raw` (blob), `reason` |
| `snapshot.committed` | `leg`, `commit`, `parent`, `cause` (`check`, `measure`, `done`, `auto`, `end`) | `request`, `left_out` (paths) |
| `request.received` | `leg`, `request`, `verb`, `body` | |
| `request.answered` | `leg`, `request`, `status`, `answer` | |

```json
{"type":"leg.started","by":"runner","data":{"id":"l7","question":"q12","family":"claude","provider":"claude","model":"<model id>","tool_version":"2.1.358","base":"b5","commit":"9f2c","brief":"aa01","quota_before":[{"window":"week","used":0.31}],"ceiling_minutes":90}}
{"type":"start.refused","by":"runner","data":{"provider":"claude","reason":"over_pace:week","question":"q12"}}
{"type":"leg.changed","by":"runner","data":{"id":"l7","state":"waiting","waiting_for":["j31"]}}
{"type":"leg.ended","by":"runner","data":{"id":"l7","state":"closed","end_class":"OK","result":"bb02","commit":"d41d","tokens":{"input":41200,"cached_input":380000,"output":9100},"agent_seconds":2710,"quota_after":[{"window":"week","used":0.33}],"stream":"cc03","raw":"dd04"}}
{"type":"snapshot.committed","by":"runner","data":{"leg":"l7","commit":"d41d","parent":"9f2c","cause":"measure","request":"7f3a"}}
{"type":"request.received","by":"runner","data":{"leg":"l7","request":"7f3a","verb":"measure","body":{"v":1,"id":"7f3a","verb":"measure","question":"q12","kind":"candidate","note":"..."}}}
{"type":"request.answered","by":"runner","data":{"leg":"l7","request":"7f3a","status":"queued","answer":{"v":1,"id":"7f3a","status":"queued","job":"j31","commit":"d41d"}}}
```

- `brief` is the brief hash of the founding issue: the hash names the stored copy.
- `request.answered` is written once per version of the answer, so the last one is what `inbox/` must hold.
- Tokens are stored by type, under the names above. A type that a tool does not report is left out.

### 5.5 Measuring

| Type | Required | Optional |
|---|---|---|
| `artifact.built` | `hash`, `commit`, `use` (`base`, `candidate`, `ceiling`, `trace`, `panel`), `toolchain`, `flags` | `log` (blob), `seconds`, `switches_off`, `expected_path` |
| `artifact.checked` | `hash`, `exact`, `checks` | `device`, `log` (blob) |
| `series.opened` | `id`, `use`, `base`, `base_artifact`, `artifact`, `evaluator_id`, `protocol_version` | `question`, `leg`, `request`, `switch`, `blind_spot`, `removes` (the resource a ceiling arm removes) |
| `job.created` | `id`, `series`, `state`, `priority`, `commit` | `arms`, `order`, `reason`, `detail` |
| `job.changed` | `id`, and at least one optional field | `state`, `arms`, `order`, `priority`, `reason`, `detail`, `wait_s`, `held_s`, `foreign`, `raw` (blob) |
| `trial.recorded` | `id`, `job`, `index`, `arm`, `artifact`, `lead_in`, `score`, `process_age_s`, `setup_s`, `path` | `started_at`, `seconds`, `start_temp_c`, `counters`, `telemetry` (blob), `interrupted` |
| `verdict.recorded` | `id`, `series`, `outcome`, `mean`, `se`, `jobs`, `plan`, `protocol_version` | `mechanism_unknown` |
| `freeze.changed` | `frozen`, `evaluator_id`, `reason` | `null_mean`, `null_se`, `null_spread` |
| `base.changed` | `id`, `commit`, `artifact`, `origin` (`public`, `ours`), `lineage`, `class` | `parent`, `pieces`, `verdict` |
| `piece.changed` | `id`, `state` (`provisional`, `confirmed`, `rider`, `dropped`, `released`) | `question`, `patch` (blob), `switch`, `value`, `se`, `base`, `verdict`, `class`, `sealed_to` |
| `calibration.recorded` | `id`, `lineage`, `evaluator_id`, `local_mean`, `official_mean`, `offset`, `error` | `trees`, `series`, `conditions` |

```json
{"type":"artifact.built","by":"bench","data":{"hash":"77cc","commit":"d41d","use":"candidate","toolchain":"toy-1","flags":"release","expected_path":"fast","log":"ee05","seconds":41}}
{"type":"artifact.checked","by":"bench","data":{"hash":"77cc","exact":true,"checks":{"full":true,"switch_off_equals_base":true,"forced_on":true},"device":"any_gpu"}}
{"type":"series.opened","by":"bench","data":{"id":"s14","use":"candidate","base":"b5","base_artifact":"11aa","artifact":"77cc","evaluator_id":"eval-1","protocol_version":1,"question":"q12","leg":"l7","request":"7f3a","switch":"P1"}}
{"type":"job.created","by":"bench","data":{"id":"j31","series":"s14","state":"queued","priority":5,"commit":"d41d"}}
{"type":"job.changed","by":"bench","data":{"id":"j31","state":"done","wait_s":640,"held_s":418,"foreign":[{"what":"unknown process","from_s":0,"to_s":600}],"raw":"ff06"}}
{"type":"trial.recorded","by":"bench","data":{"id":"t410","job":"j31","index":4,"arm":"c","artifact":"77cc","lead_in":false,"score":1500.42,"process_age_s":5.0,"setup_s":1.9,"path":"fast","start_temp_c":41,"counters":{"timed":{"items":1000}},"telemetry":"ab07"}}
{"type":"verdict.recorded","by":"bench","data":{"id":"v20","series":"s14","outcome":"continue","mean":0.30,"se":0.18,"jobs":["j31","j32"],"plan":{"looks":[2,4,8],"accept_se":2.0,"worse_se":2.0,"job_error":0.25,"job_error_source":"history","null_jobs":20,"spread_provisional":false,"smallest_gain":0.3,"blind_spot":null},"protocol_version":1}}
{"type":"freeze.changed","by":"bench","data":{"frozen":true,"evaluator_id":"eval-1","reason":"spread","null_mean":0.05,"null_se":0.13,"null_spread":0.41}}
{"type":"base.changed","by":"bench","data":{"id":"b6","commit":"a77e","artifact":"88dd","origin":"ours","lineage":"main","class":"private","parent":"b5","pieces":["p1","p3"],"verdict":"v27"}}
{"type":"piece.changed","by":"bench","data":{"id":"p3","state":"provisional","question":"q12","patch":"cd08","switch":"P1","value":0.30,"se":0.18,"base":"b5","verdict":"v20","class":"private"}}
{"type":"calibration.recorded","by":"bench","data":{"id":"x9","lineage":"main","evaluator_id":"eval-1","local_mean":1501.9,"official_mean":1500.1,"offset":1.8,"error":0.4,"trees":["u3","u5"],"series":["s8","s9"]}}
```

- `job.changed` with state `refused` has `reason` `build`, `exactness` or `path`. With state `void`, `reason` is one of the faults of D21: `foreign_process`, `temperature_gate`, `fallback_path`, `missing_trial`, `unequal_process_age`. A job whose series may not go on ends as `refused` or, once it was ready, as `void`, with `goal_closed`, `no_charter`, `no_judge` or `lock_mismatch` ([11](11-goals-and-judges.md#72-the-lock)). A job that is `ready` or `running` again keeps no fault.
- A path refusal happens before queueing: the job is created with state `refused` and is never `queued` (M0-T06).
- `outcome` is `accepted`, `worse`, `stopped`, `level`, `unresolved` or `rider`; `continue` records a look that did not decide and is not a verdict.
- Trials are appended when the job is collected, all of them, whatever the job's end. `interrupted: true` marks a run cut short. Only trials of a job in state `done` reach the judge.
- `offset` is local minus official, so a positive offset means that our card reads high.
- A base has an id because the same commit can be a base twice, under different evaluators or after a protocol change.

Amended by D57 (any-goal judges). From M0, `pack.loaded`, `series.opened` and `verdict.recorded` also carry `judge_lock`, the hash that names the judge, and `verdict.recorded` carries `origin`, which is `measured` for every verdict before M5 ([section 12.1](#121-what-m0-adds)).

### 5.6 Claims

| Type | Required | Optional |
|---|---|---|
| `claim.added` | `id`, `kind` (`price`, `closure`, `fact`, `card`, `note`), `statement`, `origin` (`measured`, `derived`, `read`, `guessed`), `evidence` (record ids), `class` | `leg`, `base`, `scope`, `topics`, `sealed_to`, `source_line`, `embargo` (series or question id), and the kind's own fields |
| `claim.changed` | `id`, and at least one optional field | `stale`, `embargo`, `reopened_by` (claim id), `withdrawn`, `reason` |

| Kind | Its own fields | Rule |
|---|---|---|
| `price` | `removed` (the resource), `value`, `se`, `jobs`, `pool` | says only how much removing this resource, by this arm, on this base, gave (D12) |
| `closure` | `form` (the exact form tested), `reason` (claim id or text), `depends_on` (claim ids), `verdict` | needs `form`, `base`, `reason` and `scope`; `verdict` must be `level` or `worse`, or the reason a measured claim (D9) |
| `card` | `mechanism`, `count` (the figure behind it), `cheapest_test`, `pool` | written at the end of a leg, embargoed until the judge has ruled (D26) |
| `fact`, `note` | none | |

```json
{"type":"claim.added","by":"bench","data":{"id":"c88","kind":"price","statement":"Removing the cost of alpha gains 3.1","origin":"measured","evidence":["s11"],"class":"private","base":"b5","scope":"this arm, this base","topics":["alpha"],"removed":"alpha","value":3.1,"se":0.18,"jobs":2,"pool":"P"}}
{"type":"claim.added","by":"runner","data":{"id":"c93","kind":"closure","statement":"Form A does not capture pool P","origin":"derived","evidence":["v31"],"class":"private","leg":"l9","base":"b5","scope":"base b5, form A only","topics":["alpha"],"form":"form A, commit 3e1b","reason":"c71","depends_on":["c71"],"verdict":"v31"}}
{"type":"claim.added","by":"runner","data":{"id":"c95","kind":"card","statement":"Two passes could share one buffer","origin":"guessed","evidence":["t410"],"class":"private","leg":"l7","base":"b5","embargo":"q12","mechanism":"one buffer for two passes","count":"18 excess of 118","cheapest_test":"a ceiling arm without the second pass","pool":"P"}}
{"type":"claim.changed","by":"runner","data":{"id":"c88","stale":true,"reason":"base changed to b6"}}
```

- Only `by: "bench"` may carry `origin: "measured"`. The ledger refuses anything else (D8).
- Two claims that say the same are two claims. Repetition never upgrades an origin.
- "Did not build", `stopped` and `unresolved` close nothing.
- On a base change every `price` becomes stale, and a build that cites a stale price is refused until it is measured again (D11).
- When a new fact touches a claim listed in a closure's `depends_on`, the scheduler files a question of origin `reopen` ([05](05-work-lifecycle.md)).
- `source_line` is required for a claim made by `import`; its origin is `read`, never `measured`.

### 5.7 Quota

| Type | Required | Optional |
|---|---|---|
| `quota.sampled` | `provider`, `window`, `used`, `source` | `resets_at`, `opened_at`, `leg`, `usable_for_planning` |
| `provider.changed` | `provider`, `state` | `until`, `reason`, `session_limit` |

```json
{"type":"quota.sampled","by":"runner","data":{"provider":"agy","window":"five_hour","used":0.18,"resets_at":"2027-01-10T23:00:00.000Z","source":"agy usage --json"}}
{"type":"provider.changed","by":"runner","data":{"provider":"codex","state":"closed","until":"2027-01-12T08:03:10.000Z","reason":"QUOTA"}}
```

`used` is a fraction from 0 to 1 of the window. A tool that reports what is left is converted. `usable_for_planning` is false for Claude samples taken before 2027-01-03 16:00 PT, when usage counts half. The states of a provider are in [07-quota.md](07-quota.md).

### 5.8 The public side and releases (M2, M3; `bar.read` from M0)

| Type | Required | Optional |
|---|---|---|
| `bar.read` | `bar`, `step` | `in_flight` |
| `public.seen` | `id`, `tree`, `first_seen` | `scores` (each with its conditions), `lineage`, `pieces`, `note` (blob), `parent` |
| `public.copied` | `piece`, `item`, `first_seen` | `minutes` |
| `prediction.recorded` | `tree`, `lineage`, `evaluator_id`, `mean`, `error` | `calibration`, `release`, `official_mean`, `official_runs`, `conditions` |
| `release.changed` | `id`, `state` (`staged`, `approved`, `sent`, `accepted`, `refused`, `unknown`), `tree` | `export_report` (blob), `chance`, `approval`, `official_id`, `result`, `reason` |

```json
{"type":"bar.read","by":"watcher","data":{"bar":1500.0,"step":6.5,"in_flight":0}}
{"type":"public.seen","by":"watcher","data":{"id":"u61","tree":"5b5b","first_seen":"2027-01-10T20:02:00.000Z","lineage":"main","scores":[{"score":1500.8,"at":"2027-01-10T20:30:00.000Z","conditions":{"queue":3}}],"pieces":["shared buffer"]}}
{"type":"public.copied","by":"watcher","data":{"piece":"p1","item":"u61","first_seen":"2027-01-10T20:02:00.000Z","minutes":25}}
{"type":"prediction.recorded","by":"bench","data":{"tree":"c0de","lineage":"main","evaluator_id":"eval-1","mean":1502.05,"error":0.44,"calibration":"x9","release":"r2"}}
{"type":"release.changed","by":"release","data":{"id":"r2","state":"approved","tree":"c0de","chance":0.84,"approval":{"tree":"c0de","expires":"2027-01-11T08:00:00.000Z","condition":"chance >= 0.85"}}}
```

`prediction.recorded` is written before the official result is known, and once more for the same tree with `official_mean` when it is. It feeds the running table of [04](04-measuring-service.md#132-the-running-table).

Until the watcher exists (M2) there are no public item ids: `calibration.recorded` then lists tree hashes in `trees`.

`tree` is a tree hash. An approval is bound to exactly one (D40). Details are in [08-privacy-and-release.md](08-privacy-and-release.md).

### 5.9 Experiments (M4)

Section 15 of the founding issue wants the size and the decision rule of every experiment in the ledger before it starts.

| Type | Required | Optional |
|---|---|---|
| `experiment.changed` | `id` (`E1` to `E6`), `state` (`planned`, `running`, `ended`, `dropped`) | `plan` (blob: question, arms, size, decision rule), `seed`, `assignment` (blob), `result` (blob), `decision`, `reason` |

```json
{"type":"experiment.changed","by":"owner","data":{"id":"E3","state":"planned","plan":"9a9a","seed":7}}
```

`planned` needs `plan`, and a plan is not replaced once the state is `running` ([experiments](../experiments.md)).

## 6. The blob store

- A blob is stored once, at `blobs/<first two digits>/<sha256>`, read-only, and never changed.
- Text blobs are UTF-8. PROPOSED: no compression inside the store, so that a name can always be checked with a standard tool.
- An artifact with several files is stored as its files plus a manifest blob. The artifact hash of section 2 is the hash of that manifest.

| Content | Kept |
|---|---|
| briefs, results, patches, verdict inputs, raw trials, telemetry series | always (D10) |
| build logs, artifacts | PROPOSED: until disk space is needed; an artifact can be rebuilt from its commit |
| normalised streams | always |
| raw vendor streams | for audit, never passed on; the oldest go first when the disk is nearly full |

Deleting a blob appends `blob.dropped` with `hash`, `kind` and `reason`, so that a missing blob is never mistaken for damage:

```json
{"type":"blob.dropped","by":"supervisor","data":{"hash":"dd04","kind":"raw_stream","reason":"disk"}}
```

## 7. The SQLite view

Only the ledger part writes it. Others open it read-only. A leg never opens it: it gets answers through `facts` and `runs`, filtered by class.

| Tables | From |
|---|---|
| `question`, `leg`, `job`, `trial`, `claim`, `quota_sample`, `calibration` | M0, required by the founding issue (section 14) |
| `meta`, `artifact`, `base`, `series`, `verdict` | M0. PROPOSED helpers: the seven tables cannot hold a build's exactness, a group of jobs, or a stored verdict |
| `state` | M0. PROPOSED helper: the current value of what is not a record of its own: attestations, `hx doctor` answers, freeze, the last bar read; from M1 also lease, pause, stop and provider states |
| `request` | M1. PROPOSED helper for idempotence |
| `public_item`, `piece` | M2 (`piece` is PROPOSED) |
| `release` | M3 |

In M0, `question` and `leg` exist and stay empty: `hx measure` from a terminal belongs to no question.

```sql
CREATE TABLE meta (
  key   TEXT PRIMARY KEY,            -- schema, last_seq, last_line_hash
  value TEXT NOT NULL
);

CREATE TABLE question (
  id             TEXT PRIMARY KEY,
  kind           TEXT NOT NULL CHECK (kind IN ('account','build','lift','combine')),
  statement      TEXT NOT NULL,
  pool           TEXT,
  price          TEXT,               -- claim id of the price that justifies it
  target         REAL,               -- in units of the pack's score
  class          TEXT NOT NULL CHECK (class IN ('open','private','sealed')),
  sealed_to      TEXT,
  card_allowance INTEGER NOT NULL,
  state          TEXT NOT NULL,      -- section 10.3
  origin         TEXT NOT NULL,
  base           TEXT,
  sources        TEXT NOT NULL DEFAULT '[]',  -- JSON list of record ids
  answer         TEXT,
  reason         TEXT,
  failures       INTEGER NOT NULL DEFAULT 0,
  pinned         INTEGER NOT NULL DEFAULT 0,
  created_at     TEXT NOT NULL,
  changed_at     TEXT NOT NULL,
  CHECK (class <> 'sealed' OR sealed_to IS NOT NULL)
);
CREATE INDEX question_state ON question (state, pinned);
CREATE INDEX question_pool  ON question (pool);

CREATE TABLE leg (
  id            TEXT PRIMARY KEY,
  question      TEXT NOT NULL REFERENCES question (id),
  family        TEXT NOT NULL,
  provider      TEXT NOT NULL,
  model         TEXT NOT NULL,
  tool_version  TEXT NOT NULL,
  base          TEXT NOT NULL,
  base_commit   TEXT NOT NULL,
  brief_hash    TEXT NOT NULL,
  succeeds      TEXT,
  session       TEXT,                -- the tool's own session id, for resume inside this leg
  state         TEXT NOT NULL CHECK (state IN ('starting','running','waiting','closed','lost')),
  end_class     TEXT,
  started_at    TEXT NOT NULL,
  ended_at      TEXT,
  agent_seconds REAL,                -- parked time excluded
  tokens        TEXT,                -- JSON by type
  quota_before  TEXT,                -- JSON by window
  quota_after   TEXT,
  commit_hash   TEXT,
  result_hash   TEXT,
  stream_hash   TEXT,
  raw_hash      TEXT
);
CREATE INDEX leg_question ON leg (question);
CREATE INDEX leg_state    ON leg (state, provider);

CREATE TABLE artifact (
  hash      TEXT PRIMARY KEY,
  commit_hash TEXT NOT NULL,
  use       TEXT NOT NULL,
  exact     INTEGER,                 -- NULL until checked
  never_exact INTEGER NOT NULL DEFAULT 0,  -- 1 for ever once built as a ceiling
  toolchain TEXT NOT NULL,
  flags     TEXT NOT NULL,
  checks    TEXT,
  expected_path TEXT,                -- a trial on another path voids the job
  log_hash  TEXT,
  built_at  TEXT NOT NULL
);
CREATE INDEX artifact_commit ON artifact (commit_hash);

CREATE TABLE base (
  id          TEXT PRIMARY KEY,
  commit_hash TEXT NOT NULL,
  artifact    TEXT NOT NULL REFERENCES artifact (hash),
  origin      TEXT NOT NULL CHECK (origin IN ('public','ours')),
  lineage     TEXT NOT NULL,
  parent      TEXT,
  pieces      TEXT NOT NULL DEFAULT '[]',
  verdict     TEXT,
  class       TEXT NOT NULL,
  since       TEXT NOT NULL
);

CREATE TABLE series (
  id               TEXT PRIMARY KEY,
  use              TEXT NOT NULL,
  question         TEXT,
  leg              TEXT,
  request          TEXT,
  base             TEXT NOT NULL REFERENCES base (id),
  base_artifact    TEXT NOT NULL,
  artifact         TEXT NOT NULL REFERENCES artifact (hash),
  evaluator_id     TEXT NOT NULL,
  protocol_version INTEGER NOT NULL,
  removes          TEXT,
  blind_spot       TEXT,
  opened_at        TEXT NOT NULL
);
CREATE INDEX series_artifact ON series (artifact);
CREATE INDEX series_question ON series (question);

CREATE TABLE job (
  id               TEXT PRIMARY KEY,
  series           TEXT NOT NULL REFERENCES series (id),
  state            TEXT NOT NULL CHECK (state IN
                     ('queued','building','checking','ready','running','done','refused','void')),
  priority         INTEGER NOT NULL,  -- 1 is highest
  commit_hash      TEXT NOT NULL,
  arms             TEXT,              -- JSON, section 3.1
  run_order        TEXT,              -- JSON, section 3.2
  evaluator_id     TEXT NOT NULL,
  protocol_version INTEGER NOT NULL,
  created_at       TEXT NOT NULL,
  started_at       TEXT,
  ended_at         TEXT,
  wait_s           REAL,
  held_s           REAL,              -- time the card was held
  foreign_seen     TEXT,              -- JSON list
  fault            TEXT,              -- reason of refused or void
  raw_hash         TEXT
);
CREATE INDEX job_queue  ON job (state, priority, created_at);
CREATE INDEX job_series ON job (series);

CREATE TABLE trial (
  id             TEXT PRIMARY KEY,
  job            TEXT NOT NULL REFERENCES job (id),
  idx            INTEGER NOT NULL,    -- position in the job, 0 is the lead-in
  arm            TEXT NOT NULL,
  role           TEXT NOT NULL,       -- copied from the job's arms
  artifact       TEXT NOT NULL,
  lead_in        INTEGER NOT NULL,
  interrupted    INTEGER NOT NULL DEFAULT 0,
  score          REAL,
  process_age_s  REAL,                -- when timing started
  setup_s        REAL,
  path           TEXT,                -- code path taken
  start_temp_c   REAL,
  seconds        REAL,
  counters       TEXT,                -- JSON by phase
  telemetry_hash TEXT,                -- clock, power and temperature series
  started_at     TEXT,
  UNIQUE (job, idx)
);
CREATE INDEX trial_artifact ON trial (artifact);

CREATE TABLE verdict (
  id               TEXT PRIMARY KEY,
  series           TEXT NOT NULL REFERENCES series (id),
  outcome          TEXT NOT NULL CHECK (outcome IN
                     ('continue','accepted','worse','stopped','level','unresolved','rider')),
  mean             REAL NOT NULL,
  se               REAL NOT NULL,
  jobs_used        INTEGER NOT NULL,
  jobs             TEXT NOT NULL,     -- JSON list of job ids
  plan             TEXT NOT NULL,     -- JSON, section 3.3
  protocol_version INTEGER NOT NULL,
  at               TEXT NOT NULL,
  UNIQUE (series, jobs_used)
);

CREATE TABLE claim (
  id            TEXT PRIMARY KEY,
  kind          TEXT NOT NULL CHECK (kind IN ('price','closure','fact','card','note')),
  statement     TEXT NOT NULL,
  origin        TEXT NOT NULL CHECK (origin IN ('measured','derived','read','guessed')),
  written_by    TEXT NOT NULL,
  leg           TEXT,
  evidence      TEXT NOT NULL DEFAULT '[]',
  base          TEXT,
  scope         TEXT,
  topics        TEXT NOT NULL DEFAULT '[]',
  class         TEXT NOT NULL CHECK (class IN ('open','private','sealed')),
  sealed_to     TEXT,
  source_line   TEXT,
  stale         INTEGER NOT NULL DEFAULT 0,
  embargo       TEXT,                 -- record whose verdict lifts it; NULL when visible
  withdrawn     INTEGER NOT NULL DEFAULT 0,
  -- price
  removed       TEXT,
  value         REAL,
  se            REAL,
  jobs          INTEGER,
  pool          TEXT,
  -- closure
  form          TEXT,
  killed_by     TEXT,
  depends_on    TEXT,                 -- JSON list of claim ids
  verdict       TEXT,
  -- card
  mechanism     TEXT,
  count_behind  TEXT,
  cheapest_test TEXT,
  added_at      TEXT NOT NULL,
  CHECK (origin <> 'measured' OR written_by = 'bench'),
  CHECK (kind <> 'price'   OR (removed IS NOT NULL AND value IS NOT NULL)),
  CHECK (kind <> 'closure' OR (form IS NOT NULL AND killed_by IS NOT NULL
                               AND base IS NOT NULL AND scope IS NOT NULL))
);
CREATE INDEX claim_kind ON claim (kind, stale);
CREATE INDEX claim_pool ON claim (pool);

CREATE TABLE quota_sample (
  provider    TEXT NOT NULL,
  win         TEXT NOT NULL,          -- window name: week, five_hour, ...
  used        REAL NOT NULL CHECK (used >= 0),
  resets_at   TEXT,
  source      TEXT NOT NULL,
  leg         TEXT,
  plannable   INTEGER NOT NULL DEFAULT 1,
  observed_at TEXT NOT NULL,
  seq         INTEGER PRIMARY KEY     -- seq of the event
);
CREATE INDEX quota_latest ON quota_sample (provider, win, observed_at);

CREATE TABLE calibration (
  id            TEXT PRIMARY KEY,
  lineage       TEXT NOT NULL,
  evaluator_id  TEXT NOT NULL,
  local_mean    REAL NOT NULL,
  official_mean REAL NOT NULL,
  offset_value  REAL NOT NULL,        -- local minus official
  error         REAL NOT NULL CHECK (error > 0),
  trees         TEXT NOT NULL DEFAULT '[]',
  series        TEXT NOT NULL DEFAULT '[]',
  conditions    TEXT,
  at            TEXT NOT NULL
);
CREATE INDEX calibration_latest ON calibration (lineage, evaluator_id, at);

-- M1
CREATE TABLE request (
  leg         TEXT NOT NULL,          -- leg id, or 'owner' for hx
  id          TEXT NOT NULL,
  verb        TEXT NOT NULL,
  body_hash   TEXT NOT NULL,
  status      TEXT NOT NULL,
  answer      TEXT NOT NULL,          -- JSON, what inbox/ must hold
  received_at TEXT NOT NULL,
  answered_at TEXT,
  PRIMARY KEY (leg, id)
);
CREATE TABLE state (                  -- from M0: attest:<provider>:<subject>, doctor:<item>:<tool>,
                                      -- freeze:<evaluator>, bar; from M1: lease, pause, drain, stop, provider:<name>
                                      -- from M5: series_goal:<series>, verdict_goal:<verdict> (section 12.4)
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL,                -- JSON
  since TEXT NOT NULL
);

-- M2
CREATE TABLE public_item (
  id         TEXT PRIMARY KEY,
  tree       TEXT NOT NULL,
  lineage    TEXT,
  parent     TEXT,
  first_seen TEXT NOT NULL,
  scores     TEXT NOT NULL DEFAULT '[]',  -- JSON: score, time, conditions of each run
  pieces     TEXT NOT NULL DEFAULT '[]',
  note_hash  TEXT,
  first_copy TEXT                     -- JSON: which piece of ours, first copy seen
);
CREATE UNIQUE INDEX public_item_tree ON public_item (tree);
CREATE TABLE piece (
  id         TEXT PRIMARY KEY,
  state      TEXT NOT NULL CHECK (state IN ('provisional','confirmed','rider','dropped','released')),
  question   TEXT,
  patch_hash TEXT NOT NULL,
  switch     TEXT NOT NULL,
  value      REAL,                    -- last measured value, and the base it was measured on
  se         REAL,
  base       TEXT,
  verdict    TEXT,
  class      TEXT NOT NULL,
  sealed_to  TEXT,
  changed_at TEXT NOT NULL
);

-- M3
CREATE TABLE release (
  id                 TEXT PRIMARY KEY,
  tree               TEXT NOT NULL,
  state              TEXT NOT NULL CHECK (state IN
                       ('staged','approved','sent','accepted','refused','unknown')),
  chance             REAL,
  approval           TEXT,            -- JSON: tree, expiry, condition
  export_report_hash TEXT,
  official_id        TEXT,
  result             TEXT,
  changed_at         TEXT NOT NULL
);
CREATE INDEX release_tree ON release (tree);
```

Notes:

- Where a column name differs from the event field, the reason is a reserved or ambiguous word: `commit_hash`, `run_order`, `foreign_seen`, `win`, `offset_value`, `killed_by`, `count_behind`.
- `never_exact` follows the **commit** as well as the artifact: when an artifact with this mark exists for a commit, every later request to use that commit as a candidate, a stack member or a release input is refused (M0-T05).
- PROPOSED indexes are those that the queue, `facts` and `hx status` need. Add others when a query is slow.

## 8. The file drop

The channel is specified in [01-architecture.md](01-architecture.md#5-the-channel-between-a-leg-and-the-harness-d3). This section gives the messages.

### 8.1 Envelope and rules

Request, `outbox/<id>.json`:

| Field | Meaning |
|---|---|
| `v` | 1 |
| `id` | chosen by `./ask`. PROPOSED: 8 random hexadecimal digits; the examples use 4 |
| `verb` | `check`, `measure`, `runs`, `facts`, `note`, `done` |
| `question` | the leg's question id, from its brief. A different id is refused |

The leg is identified by the directory the file lies in, never by a field.

Answer, `inbox/<id>.json`:

| Field | Meaning |
|---|---|
| `v`, `id` | as in the request |
| `status` | `queued`: accepted, the work is not finished. `done`: finished, see the other fields. `refused`: understood and not allowed, or the build failed. `error`: the request itself is wrong |
| `final` | PROPOSED: `false` while the file may still be replaced |
| `reason`, `detail` | for `refused` and `error`: a code from section 8.8 and one sentence |

- **Idempotence.** The key is (leg, id). A repeated id with the same body returns the stored answer and starts nothing. A repeated id with another body gets `error` with `id_reused`.
- **After a crash.** A request file without a stored answer is processed. An answer that is stored but missing in `inbox/` is written again.
- **No waiting.** The first answer comes within seconds. No verb blocks on a build or the queue.
- **Size.** PROPOSED: a request is at most 64 kB. Anything larger is a file in the clone.
- A request that cannot be parsed is moved to `outbox/bad/` and answered with `error` if its id can be read from the file name.

**The `./ask` program.** PROPOSED command lines:

```
./ask check    [--note TEXT]
./ask measure  --kind candidate|ceiling|trace [--switch NAME] [--removes RESOURCE] [--blind-spot ID] [--note TEXT]
./ask runs     [--job ID] [--series ID] [--question ID] [--commit HASH] [--base ID] [--limit N] [--telemetry]
./ask facts    TOPIC [--kind KIND]
./ask note     FILE.json
./ask done     [--waiting]
               any verb: [--id ID]   repeat an earlier request
```

It writes the request, waits at most 20 seconds for a first answer, prints the answer file's path and content, and exits: 0 when an answer was printed, 1 when that answer is `refused` or `error`, 2 for a wrong command line, 3 when no answer came in time (the request stands; read `inbox/<id>.json` later). It holds no credential and uses no network.

### 8.2 `check`

Snapshot, clean build and exactness. No timed run, and no card allowance used.

```jsonc
// outbox/1a01.json
{"v":1,"id":"1a01","verb":"check","question":"q12","note":"first version"}
// inbox/1a01.json, within seconds
{"v":1,"id":"1a01","status":"queued","commit":"9f2c...","final":false}
// when it ends
{"v":1,"id":"1a01","status":"done","commit":"9f2c...","artifact":"77cc...","exact":true,"final":true}
// or, when the build or the exactness check fails
{"v":1,"id":"1a01","status":"refused","commit":"9f2c...","reason":"exactness","detail":"output 1023 differs","log":"inbox/1a01.log","final":true}
```

A `check` creates no `job` record. PROPOSED: where the pack's `check` needs the evaluator, it runs as a short job in the same queue, and the first answer carries its `job` id.

### 8.3 `measure`

Snapshot, commit, check, then a job.

```jsonc
// outbox/7f3a.json
{"v":1,"id":"7f3a","verb":"measure","question":"q12","kind":"candidate","switch":"P1","note":"..."}
// inbox/7f3a.json, within seconds
{"v":1,"id":"7f3a","status":"queued","job":"j31","commit":"9f2c...","final":false}
// inbox/7f3a.json, after the first look
{"v":1,"id":"7f3a","status":"done","job":"j31","outcome":"continue","mean":0.30,"se":0.18,"jobs_used":2,"final":false}
// inbox/7f3a.json, when the judge has ruled
{"v":1,"id":"7f3a","status":"done","job":"j31","outcome":"accepted","mean":0.31,"se":0.12,"jobs_used":4,"verdict":"v22","final":true}
// or
{"v":1,"id":"7f3a","status":"refused","job":"j31","reason":"path","detail":"tests/reference.txt is not editable","final":true}
```

| `kind` | Effect |
|---|---|
| `candidate` | must be exact; judged at the looks of D22. PROPOSED: `blind_spot` may name an id of the pack's list, for a piece that may end as `rider` ([04](04-measuring-service.md#86-riders)) |
| `ceiling` | marks the build non-exact for ever. Never a candidate, never in a stack or a release. `removes` is required and names the resource taken away. The answer is a price: `"outcome":"priced"`, `claim`, `mean`, `se`, `jobs_used` |
| `trace` | an instrumented run. Never enters a verdict. The answer is `"outcome":"traced"` with the trial ids to read with `runs` |

- `job` is the first job of the series. Later jobs are scheduled by the service.
- A void job is repeated by the service. The answer then stays `queued`, with `"voided":1`.
- PROPOSED: no mean is reported before the first look. One-job numbers steered whole lanes [F].
- PROPOSED: `level`, `unresolved` and `stopped` carry `"closes_nothing": true` where D9 says so (`stopped`, `unresolved`).

OPEN: the founding issue gives each leg "three jobs of its own asking before a verdict, one queued at a time", while a candidate's first look needs two jobs. PROPOSED reading: one `measure` counts as one against the allowance, whatever number of jobs the service schedules for it. [04](04-measuring-service.md) settles it.

### 8.4 `runs`

Queries stored trials, read only, without the card (D10).

```jsonc
// outbox/2b02.json
{"v":1,"id":"2b02","verb":"runs","question":"q12","where":{"base":"b5","commit":"9f2c..."},"limit":200,"telemetry":false}
// inbox/2b02.json
{"v":1,"id":"2b02","status":"done","count":24,"withheld":0,"file":"inbox/2b02.jsonl","final":true}
```

- `where` takes `job`, `series`, `question`, `commit`, `artifact` and `base`, joined by "and". An empty `where` returns the latest trials.
- The result file holds one line per trial: the fields of the `trial` table, plus `series`, `evaluator_id`, `protocol_version`, and the state of the job.
- With `telemetry`, the series files are copied to `inbox/2b02/`.
- Filtered by class: a trial has the class of its question, or `private` if it has none. Trials of a sibling leg on the same question are left out until the judge has ruled (D26). `withheld` counts what was left out, without saying what.
- PROPOSED: trials of a series that has not reached its first look are left out, for the reason given in 8.3.

### 8.5 `facts`

Reads claims by topic, filtered by class and base.

```jsonc
// outbox/3c03.json
{"v":1,"id":"3c03","verb":"facts","question":"q12","topic":"alpha","kind":null}
// inbox/3c03.json
{"v":1,"id":"3c03","status":"done","final":true,"claims":[
  {"id":"c88","kind":"price","origin":"measured","statement":"Removing the cost of alpha gains 3.1","base":"b5","stale":false,"scope":"this arm, this base","value":3.1,"se":0.18,"jobs":2,"evidence":["s11"]}]}
```

- Claims of another base are returned only when marked `stale` or when they name no base, so that a leg sees what may have expired.
- Embargoed and withdrawn claims are never returned.
- PROPOSED: the topic `board` returns who is working on what: question id, kind, pool, family and state, never a finding (D29).

### 8.6 `note`

Posts a claim. The leg is its source, and the class is that of the leg's question.

```jsonc
// outbox/4d04.json
{"v":1,"id":"4d04","verb":"note","question":"q12","claim":{"kind":"fact","origin":"derived","statement":"Phase B runs alpha twice per block","evidence":["t410","t411"],"base":"b5","scope":"phase B","topics":["alpha"]}}
// inbox/4d04.json
{"v":1,"id":"4d04","status":"done","claim":"c96","origin":"derived","final":true}
// or
{"v":1,"id":"4d04","status":"refused","reason":"origin","detail":"only the bench writes measured","final":true}
```

- `kind` is `fact`, `closure`, `card` or `note`. A `price` comes from a `ceiling` measurement.
- `origin` is `guessed` or `derived`. PROPOSED: `derived` needs at least one evidence id that exists and is visible to the leg; otherwise the claim is stored as `guessed`, and the answer says so.
- A `closure` that lacks a field of section 5.6, or that rests on `stopped`, `unresolved` or a failed build, is refused.
- PROPOSED: a statement is at most 600 characters. A long table goes into `result.json`.

### 8.7 `done`

Hands in `result.json`, or parks the leg.

```jsonc
// outbox/5e05.json: finished
{"v":1,"id":"5e05","verb":"done","question":"q12","state":"finished"}
// inbox/5e05.json
{"v":1,"id":"5e05","status":"done","commit":"d41d...","final":true}
// or: the result does not validate; the leg may correct it and send a new request
{"v":1,"id":"5e05","status":"refused","reason":"result_invalid","detail":"answer: missing","final":true}

// outbox/6f06.json: nothing to do until the verdict
{"v":1,"id":"6f06","verb":"done","question":"q12","state":"waiting","waiting_for":["j31"]}
// inbox/6f06.json; the tool then exits, and the leg is parked
{"v":1,"id":"6f06","status":"done","parked":true,"final":true}
```

- PROPOSED: `state` is a field of the request, with the values `finished` (default) and `waiting`.
- On both, the runner snapshots and commits the clone. On `finished` the bench rebuilds from the commit that `result.json` names.
- `waiting` without a queued or running job is refused with `nothing_to_wait_for`.
- PROPOSED: `result.json` is optional when parking. If present, its `unfinished` text is used in the brief of a fresh leg, should the session not be resumed.

### 8.8 Reasons

PROPOSED codes, one list for all verbs:

| `status` | `reason` | Meaning |
|---|---|---|
| `refused` | `path` | a changed path is outside the pack's editable list |
| | `build`, `exactness` | the build or the check failed; `log` names a file |
| | `marked_ceiling` | the commit was once built as a ceiling arm |
| | `allowance` | the leg's card allowance is used up |
| | `one_at_a_time` | the leg already has a job queued |
| | `stale_price` | the build cites a price that must be measured again |
| | `class` | the leg's vendor is not cleared for this verb: a `measure` from a leg cleared for `open` only ([08](08-privacy-and-release.md#3-what-each-family-may-see)) |
| | `blind_spot` | the id is not in the pack's list |
| | `origin`, `closure_incomplete` | the claim breaks a rule of section 5.6 |
| | `result_invalid`, `nothing_to_wait_for` | see 8.7 |
| | `closed` | the question is closed or the leg is ending |
| `error` | `bad_request`, `id_reused`, `wrong_question`, `too_large` | the request itself is wrong |

A leg is never told that a record exists which it may not see. A filtered query returns less, with the count `withheld`.

## 9. What a leg leaves behind

| File, in `$HX_HOME/legs/<leg-id>/` | Written by | Passed to a successor |
|---|---|---|
| `brief.md` | runner | no: the brief is compiled again |
| `result.json` | the leg, copied by the runner | as records: answer, evidence, unfinished work |
| `normal.stream.jsonl` | adapter | no |
| `raw/stdout.jsonl`, `raw/stderr.txt` | the vendor's tool | never; kept for audit |

A successor of any family receives three things: the recompiled brief, the diff of the last snapshot against the base, and the question's verdicts (D7).

### 9.1 `brief.md`

Markdown, rendered by a program from the ledger. Its content is in [05-work-lifecycle.md](05-work-lifecycle.md). As data:

- its hash is the hash of its bytes, and the stored blob is the reference;
- it starts with a line that names leg, question, base, class and allowance;
- every number in its measured facts is followed by the id of the record it comes from, in the form `[c88]`, so that a program can check it (M1).

### 9.2 `result.json`

```json
{
  "v": 1,
  "question": "q12",
  "answer": "decisive",
  "summary": "Form B captures about a third of the pool and is exact.",
  "commit": "last",
  "evidence": ["v22", "c96"],
  "cards": [
    {
      "mechanism": "one buffer for two passes",
      "origin": "guessed",
      "count": "18 excess of 118 in phase B",
      "cheapest_test": "a ceiling arm without the second pass",
      "pool": "P"
    }
  ],
  "account": [],
  "surprises": ["the predicted counter did not move"],
  "unfinished": "The second pass still copies the header."
}
```

| Field | Required | Rule |
|---|---|---|
| `v` | yes | 1 |
| `question` | yes | the leg's question |
| `answer` | yes | `decisive`, `partial` or `blocked` |
| `summary` | yes | PROPOSED: one or two sentences, at most 400 characters |
| `commit` | yes | a commit hash returned to this leg, or PROPOSED: `"last"`, the snapshot taken by this `done`. The runner replaces `last` by the hash. A leg that changed nothing gets its base commit |
| `evidence` | yes, may be empty unless `answer` is `decisive` | ids of records that exist and are visible to the leg |
| `cards` | yes, 0 to 3 | origin `guessed` or `derived`; each becomes a `card` claim under embargo |
| `account` | PROPOSED, only for kind `account`; a `decisive` one needs at least one row, unless the question belongs to a goal and names no pool | rows of the table must / does / excess / owner: `{"what":"...","must":100,"does":118,"excess":18,"unit":"...","owner":"alpha","evidence":["t410"]}` |
| `surprises` | yes, may be empty | list of short texts |
| `unfinished` | yes, may be empty | text for the successor |

**A leg counts only if its `result.json` validates and its commit exists (D31).** An exit code or a "success" field proves nothing. A leg without a valid result gets one continuation asking for it, then the end class `NO_ARTIFACT`.

`answer` is the leg's own view. Whether the question closes is decided by the verdict and the rules of [05](05-work-lifecycle.md), not by this field.

### 9.3 The normalised event stream

One JSON object per line, the same for all three tools. The five kinds are those of the adapter's `events` operation.

| Kind | Fields |
|---|---|
| `text` | `chars`, `text` |
| `tool` | `name`, `phase` (`start`, `end`), `ok`, `denied`, `summary` |
| `usage` | `tokens` by type, `cumulative` (true when the tool reports running totals) |
| `limit` | `what` (`quota`, `throttle`, `unknown`), `window`, `used`, `resets_at`, `raw_text` |
| `end` | `exit_code`, `signal`, `reported` (what the tool said of itself), `is_error` |

```json
{"v":1,"n":1,"ts":"2027-01-10T21:14:05.000Z","kind":"text","chars":38,"text":"Reading the trials of base b5 first."}
{"v":1,"n":2,"ts":"2027-01-10T21:14:09.000Z","kind":"tool","name":"shell","phase":"end","ok":true,"denied":false,"summary":"./ask runs --base b5"}
{"v":1,"n":3,"ts":"2027-01-10T21:15:00.000Z","kind":"usage","tokens":{"input":1200,"output":310},"cumulative":false}
{"v":1,"n":4,"ts":"2027-01-10T21:50:00.000Z","kind":"limit","what":"quota","window":"week","used":null,"resets_at":"2027-01-12T00:00:00.000Z","raw_text":"You've hit your weekly limit"}
{"v":1,"n":5,"ts":"2027-01-10T21:50:01.000Z","kind":"end","exit_code":1,"signal":null,"reported":"success","is_error":true}
```

`ts` is stamped by the harness on arrival. The mapping from each vendor's stream is in [06-adapters.md](06-adapters.md). A vendor line that no rule maps is counted and kept in the raw stream only.

## 10. Life of each record

### 10.1 Job

`queued > building > checking > ready > running > done`, or `refused`, or `void`. Only `running` holds the card.

| From | To | When |
|---|---|---|
| (new) | `queued` | the snapshot is committed and its paths are allowed |
| (new) | `refused` | reason `path` |
| `queued` | `building` | a build slot is free |
| `building` | `checking` | the artifact is stored |
| `building` | `refused` | reason `build` |
| `checking` | `ready` | exact, or kind `ceiling` or `trace` |
| `checking` | `refused` | reason `exactness` |
| `queued` | `ready` | a later job of a series: its artifacts are already pinned |
| `ready` | `running` | first in the queue, the card is free, the lock is taken |
| `running` | `done` | every planned trial was collected |
| `running` | `void` | a recorded fault of D21. The service queues a new job in the same series |
| `running` | `ready` | the job is absent on the evaluator after a crash, or was cancelled by `hx stop`. Its trials are marked `interrupted` |
| `building`, `checking` | `queued` | the supervisor was killed; the step is repeated |

`done`, `refused` and `void` are final.

### 10.2 Leg

`starting > running > waiting > running > closed`, or `lost` with a class. A `waiting` leg holds no provider slot, its ceiling clock stops, and it is never `HUNG`. `closed` needs a valid result (D31); every other end is `lost` with one of the classes of [EVIDENCE.md](../EVIDENCE.md), section 5. PROPOSED: a leg that the harness itself stopped before it wrote a result (a verdict, its ceiling, its quota cap, `hx stop`) is `closed` with end class `OK`, a null `result` and the stop reason in `reason`. It does not count as finished work: what it leaves is its snapshot and the ledger's verdicts, and the question is closed or continued from those.

### 10.3 Question

The founding issue names no states. PROPOSED: `open > active > closed`, with `waiting` while all its legs are parked, and `blocked` when only the owner can move it (failed twice, a model's refusal). `hx drop` closes it with the reason `owner`. The rules are in [05-work-lifecycle.md](05-work-lifecycle.md).

### 10.4 Series and verdict

A series is open until its outcome is something other than `continue`. A verdict is never changed. A new protocol version starts a new null history, closes every open series without a verdict, and has the champion confirmed again.

### 10.5 Claim

`embargoed > visible > stale`, or withdrawn. A stale price returns to use only as a new claim from a new measurement. A closure whose reason has been touched keeps its text and gets `reopened_by`.

### 10.6 Piece, base and release

| Record | States |
|---|---|
| piece | `provisional > confirmed > released`, or `rider`, or `dropped` |
| base | current until the next `base.changed` |
| release | `staged > approved > sent > accepted / refused / unknown`; `unknown` ends by a search of the public list for the tree hash, never by a second submission |

## 11. Decisions covered

| Decision | Where |
|---|---|
| D7, any worker can be replaced from files alone | section 9 |
| D8, a claim carries its origin; only the bench writes `measured` | sections 5.6, 7, 8.6 |
| D9, what a closure names, and what closes nothing | sections 5.6, 8.6 |
| D10, every trial is kept and can be queried without the card | sections 5.5, 6, 8.4 |
| D11, prices expire with the base | sections 5.6, 10.5 |
| D3, the file drop | section 8 |
| D31, an exit code is never proof of work | section 9.2 |

## 12. Records of goals and judges

Amended by D42 to D57 (any-goal judges). This section adds the records that [11-goals-and-judges.md](11-goals-and-judges.md) needs. All of it is PROPOSED. Section 12.1 is built in M0; the rest in [M5](../milestones/M5.md).

### 12.1 What M0 adds

| Event | Field | Value |
|---|---|---|
| `pack.loaded` | `judge_kind`, `judge_lock` | `program`; the lock hash of the judge ([04](04-measuring-service.md#174-versions)) |
| `series.opened` | `judge_lock` | the same hash |
| `verdict.recorded` | `judge_lock`, `origin` | the same hash; `measured` |

The view gains `series.judge_lock`, `verdict.judge_lock` and `verdict.origin`. The export that M0-T08 compares includes them.

### 12.2 Identifiers

| Prefix | Record | Prefix | Record |
|---|---|---|---|
| `g1` | goal (its charter) | `z4` | exploit |
| `m3` | measurement plan | `a17` | action |
| `k2` | judge | `o52` | observation |
| `n1` | anchor set | | |

A judge issue is a claim (`c`). The shapes of the charter, the plan, the lock and the anchor set are in [11-goals-and-judges.md](11-goals-and-judges.md); each is stored as a blob.

### 12.3 New events

| Type | Required | Optional | By |
|---|---|---|---|
| `charter.recorded` | `id`, `charter` (blob), `state` | `class` | owner |
| `charter.changed` | `id`, and at least one optional field | `state` (`active`, `done`, `ended`, `stopped`), `done_rule`, `charter` (blob), `reason`, `evidence` (metric, value, origin, rung and record id that met the done rule; a closing written before this field has none) | owner |
| `plan.recorded` | `id`, `goal`, `kind`, `plan` (blob), `valid` | `leg`, `costs` | runner; owner for a plan that the owner records with `hx judge plan`, which has no `leg` |
| `judge.changed` | `id`, `goal`, `state` | `plan`, `version`, `kind`, `lock` (blob), `lock_hash`, `report` (blob), `supersedes`, `reason` | owner for `proposed`, `locked`, `rejected`, `superseded`; runner for `building`, and for `rejected` after a question failed twice; bench for `tested` |
| `judge.tested` | `judge`, `report` (blob), `failed` (test ids) | `not_run` (test ids), `attacker` (family, model, tool version, allowance) | bench |
| `exploit.changed` | `id`, `judge`, `state` (`open`, `guarded`, `declared`) | `series`, `commit`, `mechanism`, `by` | bench; owner for `declared` |
| `anchors.recorded` | `id`, `goal`, `hash`, `items`, `pairs` | `lineages` | bench |
| `rating.recorded` | `set`, `pair`, `choice` (`a`, `b`, `tie`), `use` (`test`, `fit`, `retest`, `audit`, `fresh`, `promotion`) | `seconds` | owner |
| `action.changed` | `id`, `state`, `type`, `mode`, `payload` (hash) | `goal`, `job`, `slot`, `approval`, `outside_id`, `prediction`, `guard_failed`, `canary` | release |
| `observation.recorded` | `id`, `metric`, `value`, `source` (`interface`, `import`) | `action`, `horizon_s`, `at_source`, `unexplained` | watcher |

```json
{"type":"charter.recorded","by":"owner","data":{"id":"g1","charter":"1c1c","state":"draft","class":"private"}}
{"type":"judge.changed","by":"owner","data":{"id":"k1","goal":"g1","state":"locked","kind":"pairwise","version":1,"lock":"2d2d","lock_hash":"3e3e"}}
{"type":"judge.tested","by":"bench","data":{"judge":"k1","report":"4f4f","failed":["J-11"],"attacker":{"family":"claude","model":"<model id>","tool_version":"<version>","allowance":3}}}
{"type":"rating.recorded","by":"owner","data":{"set":"n1","pair":"n1-p13","choice":"a","use":"test"}}
{"type":"action.changed","by":"release","data":{"id":"a17","state":"approved","type":"post","mode":"manual","payload":"5a5a","goal":"g2","approval":{"payload":"5a5a","expires":"2027-02-02T08:00:00.000Z"}}}
{"type":"observation.recorded","by":"watcher","data":{"id":"o52","metric":"follows_24h","value":41,"source":"interface","action":"a17","horizon_s":86400}}
```

No event holds an account's name; an action's `outside_id` is the id the other side gave the item.

### 12.4 Changed events

| Type | Gains |
|---|---|
| `verdict.recorded` | `rung` (`outcome`, `leading`, `local`); optional `goal`, `tripwire`, `audit_author`, `author_overlap`, `single_family`. Its `plan` gains `reduce` and `se_floor`, and `tripwires` where the judge has any ([04](04-measuring-service.md#172-what-the-rule-gains)); an event without them is read as `arms`, 0 and none |
| `trial.recorded` | optional `pair`, `half`, `grades` (blob), `slot`, `action`. For a trial of kind `pairwise` or `blocks`, `process_age_s`, `setup_s` and `path` are `null` |
| `leg.started` | `purpose` (`work`, `grade`; absent: `work`) and optional `job`. `question` is absent for a grading session |
| `question.created` | `kind` gains `measure-design`, `judge-build`, `break`; optional `goal`, `judge` |
| `claim.added` | `kind` gains `issue`, with its own fields `judge`, `stage`, `direction` (`over`, `under`); `origin` gains `observed`, `graded`, `owner` |
| `calibration.recorded` | optional `kind` (`offset`, `relation`; absent: `offset`), `from_metric`, `to_metric`, `slope`, `intercept`, `residual`, `points`, `state` (`unproven`, `proven`, `stale`) |
| `prediction.recorded` | optional `action`, `metric` |
| `freeze.changed` | `reason` gains `agreement`, `drift`, `divergence`, `issue`, `model_changed`; optional `judge` |
| `base.changed` | optional `owner_confirmed`, `audit` (`pass`) |
| `attest.recorded` | `subject` gains `action_terms` |
| `series.opened` | `use` gains `exploit`; optional `goal`: the goal it is measured for |

**The goal of a result.** Two judges made from one pack can have the same lock hash, so a lock does not name a goal. `series.opened` and `verdict.recorded` therefore carry an optional `goal`. The ledger refuses one that it does not know, and a verdict whose goal is not that of its series. A reader takes the verdict's own `goal`, else the series', else the question's, else the goal of the judge that the lock names. When that lock serves judges of different goals, the result belongs to none of them. Events without the field replay unchanged. PROPOSED: the view keeps both in `state` (`series_goal:<id>`, `verdict_goal:<id>`) and not in columns, so that a view made before the field existed can still be read without a rebuild.

**Origins by writer.** On a claim or a reading, the ledger refuses `measured` and `graded` from any part but the bench, `observed` from any but the watcher, and `owner` from anything but the owner's command, as section 5.6 refuses `measured` today. Every verdict is written by the bench; the ledger derives its origin from the lock of its judge ([11](11-goals-and-judges.md#8-origins-d50)) and refuses a verdict that carries another, so a graded verdict cannot be stored as `measured`. Two records that say the same are two records: neither repetition nor agreement in a panel raises an origin (D8, D50).

### 12.5 Tables

```sql
CREATE TABLE goal (
  id         TEXT PRIMARY KEY,
  state      TEXT NOT NULL CHECK (state IN ('draft','active','done','ended','stopped')),
  charter    TEXT NOT NULL,           -- blob
  done_rule  TEXT,                    -- JSON, set at adoption
  class      TEXT NOT NULL,
  horizon    TEXT,
  created_at TEXT NOT NULL,
  changed_at TEXT NOT NULL
);
CREATE TABLE plan (
  id TEXT PRIMARY KEY, goal TEXT NOT NULL REFERENCES goal (id), kind TEXT NOT NULL,
  plan_hash TEXT NOT NULL, leg TEXT, valid INTEGER NOT NULL, costs TEXT, at TEXT NOT NULL
);
CREATE TABLE judge (
  id             TEXT PRIMARY KEY,
  goal           TEXT NOT NULL REFERENCES goal (id),
  version        INTEGER NOT NULL,
  kind           TEXT NOT NULL CHECK (kind IN ('program','pairwise','blocks')),
  state          TEXT NOT NULL CHECK (state IN ('proposed','building','tested','locked','superseded','rejected')),
  plan           TEXT,
  lock_hash      TEXT,                -- the judge_lock of its series and verdicts
  report_hash    TEXT,
  audit_uses     INTEGER NOT NULL DEFAULT 0,
  audit_uses_max INTEGER,
  supersedes     TEXT,
  changed_at     TEXT NOT NULL,
  UNIQUE (goal, version)
);
CREATE TABLE exploit (
  id TEXT PRIMARY KEY, judge TEXT NOT NULL REFERENCES judge (id),
  state TEXT NOT NULL CHECK (state IN ('open','guarded','declared')),
  mechanism TEXT NOT NULL, commit_hash TEXT, guarded_by TEXT
);
CREATE TABLE anchor_set (
  id TEXT PRIMARY KEY, goal TEXT NOT NULL REFERENCES goal (id), set_hash TEXT NOT NULL,
  items TEXT NOT NULL, pairs TEXT NOT NULL, at TEXT NOT NULL
);
CREATE TABLE rating (
  set_id TEXT NOT NULL, pair TEXT NOT NULL, seq INTEGER NOT NULL,
  choice TEXT NOT NULL CHECK (choice IN ('a','b','tie')),
  use TEXT NOT NULL, rated_at TEXT NOT NULL,
  PRIMARY KEY (set_id, pair, seq)
);
CREATE TABLE action (
  id         TEXT PRIMARY KEY,
  goal       TEXT NOT NULL,
  type       TEXT NOT NULL,
  mode       TEXT NOT NULL CHECK (mode IN ('manual','interface')),
  payload    TEXT NOT NULL,           -- hash
  state      TEXT NOT NULL CHECK (state IN ('staged','approved','sent','handed','done','refused','unknown')),
  job        TEXT, slot INTEGER, outside_id TEXT, approval TEXT,
  canary     INTEGER NOT NULL DEFAULT 0,
  changed_at TEXT NOT NULL,
  UNIQUE (payload)
);
CREATE TABLE observation (
  id TEXT PRIMARY KEY, metric TEXT NOT NULL, value REAL NOT NULL, source TEXT NOT NULL,
  action TEXT, horizon_s INTEGER, unexplained INTEGER NOT NULL DEFAULT 0, read_at TEXT NOT NULL
);
```

- The view also gains the columns of section 12.4: `verdict.rung`, `leg.purpose`, the relation columns of `calibration`, `base.owner_confirmed`. The `CHECK` lists of `question.kind`, `claim.kind` and `claim.origin` grow by the new values, and the check that binds `measured` to the bench is repeated for the three new origins.
- `artifact.never_exact` is also set for the commit and artifact of an exploit entry, with the same effect as for a ceiling build.
- A leg never opens any of these tables. `rating`, `anchor_set` and the audit's blobs are never returned by any verb of the file drop.

### 12.6 The file drop

| Verb | Change |
|---|---|
| `check` | for a `measure-design` leg it validates `plan.toml`. For a `judge-build` leg it runs the suite on the draft and returns the ids of the failed tests, with no content of the audit |
| `measure` | `--kind exploit --mechanism TEXT`, for a `break` leg only: the build is measured under the draft judge and marked for ever. Under a `pairwise` or `blocks` judge the answer has the same fields as today |
| `runs` | trials of a `pairwise` series return the pair's score, never a grader's text or family; nothing of the audit |
| `facts` | never returns an exploit, a rating or an audit case |
| `note` | accepts a claim of kind `issue`: `{"kind":"issue","judge":"k1","stage":"compare","direction":"over","statement":"...","evidence":["v31"]}` |
| `done` | `answer: "blocked"` with `issue` in `result.json` is a normal end (section 12.7) |
| `grade` (new) | for a grading session only: `./ask grade FILE.json`, with one object per pair of its sheet |

```jsonc
// outbox/8a08.json, from a grading session
{"v":1,"id":"8a08","verb":"grade","sheet":"h7","grades":[{"pair":"s3","alone":{"left":3,"right":4},"left_first":"right","right_first":"right"}]}
// inbox/8a08.json
{"v":1,"id":"8a08","status":"done","final":true}
```

`alone` holds each item's grade against the criteria, given before the pair is compared. `left_first` and `right_first` are the choices (`left`, `right`, `tie`) in the two orders of showing; when they differ, the pair scores 0.5. A sheet names no arm, no author and no other vote. A second `grade` for the same sheet is refused.

New reasons for section 8.8. `hx measure` gives the same words to the owner:

| `status` | `reason` | Meaning |
|---|---|---|
| `refused` | `no_charter` | the ledger has goals and this work belongs to none of them, or several are open and none is named |
| | `no_judge` | the goal has no locked judge, and this work needs one. No job runs and no verdict is written. A judge that was locked before packs were tied to it gives this reason too: it has to be tested and locked again |
| | `goal_closed` | the goal has ended; nothing more is measured for it |
| | `evaluator_busy` | a check needs the evaluator, and another program uses it; ask again later |
| | `lock_mismatch` | the judge's files on disk do not give its lock hash |
| | `gate:<stage>` | a gate of the judge failed on this entry, or one of its programs gave no answer; no timed run was made |
| | `plan_invalid` | the plan lacks a part; `detail` names it |
| | `not_supported` | `--kind exploit` from a `break` leg: exploit requests are not measured yet, and nothing was run ([05](05-work-lifecycle.md#10-questions-about-the-judge)) |
| | `not_break_leg`, `marked_exploit` | `--kind exploit` from another kind of leg; a commit once sent as an exploit |
| | `sheet_done` | the sheet has already been graded |

### 12.7 `result.json`

The `evidence` of a result may name the goal that the leg works for, when the leg may see that goal: an account of what is known rests on what the owner asked. The evidence of a note may not: a note that names only its goal stays `guessed`.

Two optional fields: `plan`, the path of the plan a `measure-design` leg hands in; and `issue`, the id of a claim of kind `issue`. A leg that ends with `answer: "blocked"` and a valid `issue` has ended normally: the end is not a failure of the question ([05-work-lifecycle.md](05-work-lifecycle.md#10-questions-about-the-judge)).

### 12.8 Life of the new records

| Record | States |
|---|---|
| goal | `draft > active > done / ended / stopped`. `active` needs a done rule, which only `hx judge adopt` writes |
| judge | `proposed > building > tested > locked > superseded`, or `rejected`. Only `locked` gives verdicts |
| exploit | `open > guarded / declared`. A judge with an `open` exploit cannot be locked |
| relation | `unproven > proven > stale`, and back to `unproven` when it is fitted again on fresh points |
| action | `staged > approved > sent > done / refused / unknown`; in mode `manual`, `staged > approved > handed > done`. `unknown` ends by `observe find`, never by a second send |

## 13. Records of the strategic tier

Amended by D59 to D64 (strategic partner and owner loop). This section adds the records that [12-strategist-and-owner-loop.md](12-strategist-and-owner-loop.md) needs. All of it is PROPOSED and built in [M6](../milestones/M6.md).

### 13.1 Identifiers

| Prefix | Record | Prefix | Record |
|---|---|---|---|
| `pr1` | strategist proposal | `sn4` | strategist briefing notebook (`strategist_note` blob) |
| `sr7` | strategist wake-up run | `db2` | owner 1-on-1 debrief |

### 13.2 New events

| Type | Required | Optional | By |
|---|---|---|---|
| `strategist.woke` | `id`, `goal`, `trigger` (`talk`, `digest`, `event`), `provider`, `model`, `tool_version` | `events_since`, `tokens`, `quota_before`, `quota_after`, `end_class` | runner |
| `strategist.noted` | `id`, `goal`, `run`, `notebook` (blob), `valid` | `digest` (blob), `compacted` | runner |
| `proposal.changed` | `id`, `goal`, `action` (`ask`, `pin`, `drop`, `reopen`), `state` (`staged`, `accepted`, `rejected`, `expired`, `refused`), `payload` (JSON) | `run`, `question`, `reason`, `by_owner` | runner (for `staged`, `expired`, `refused`), owner (for `accepted`, `rejected`) |
| `debrief.recorded` | `id`, `leg`, `mode` (`resume`, `fallback`), `provider`, `transcript` (blob) | `seconds`, `tokens` | runner |

### 13.3 Changed events and tables

- `question.created`: `origin` gains `strategist`; optional `unsteered` (boolean) marks a question on the reserved exploratory lane (D62).
- `charter.recorded` / `charter.changed`: `[budget]` gains optional `strategist_share` (default `0.05`); optional `strategist` config (`enabled`, `mode: propose|file`, `provider`).
- `proposal` table: `id`, `goal`, `run`, `action`, `state`, `payload`, `question`, `reason`, `created_at`, `changed_at`.
- `strategist_run` table: `id`, `goal`, `trigger`, `provider`, `model`, `notebook_hash`, `digest_hash`, `tokens`, `started_at`, `ended_at`.
- `debrief` table: `id`, `leg`, `mode`, `provider`, `transcript_hash`, `started_at`, `ended_at`. Debrief blobs never enter `facts`, `runs`, briefs or clones.

### 13.4 New refusal reasons

| `status` | `reason` | Meaning |
|---|---|---|
| `refused` | `unsteered_lane` | a strategist proposal or filing targeted the reserved unsteered exploratory lane (D62) |
| | `strategist_cap` | `file` mode reached its 24-hour or open-queue cap (D61) |
| | `leg_running` | `hx leg debrief` was called on a leg that is still running (D63) |
| | `uncited_number` | a strategist notebook contained a number without a ledger record ID (D60) |

## 14. Records of a goal with a keeper and workers

Added on 2026-12-26 for a goal that is started with `hx` alone. One model, the keeper, stays with the goal and opens tasks; workers do them. The owner asked for a personal first version made of basic primitives, so these records say only what was said, what was asked for, what was kept, who ran, which instruments are in use and how their calls ended. They hold no question, leg, claim, price, job, trial or verdict: hx keeps what an instrument prints and does not read it ([03](03-pack-interface.md#13-the-versions-and-the-instruments-of-a-goal-that-is-started-with-hx)). The charter stays the record of the sections above, and is only ever `active`, then `ended`. All of it is PROPOSED.

There is one home, and so one ledger, per goal. Its charter always has the id `g1`.

### 14.1 Identifiers

| Form | Record | Form | Record |
|---|---|---|---|
| `t3` | task | `n4` | message |
| `t3.2` | the second version kept of task `t3` | `w7` | session |
| `t0` | the first version: the project as it was at the start. No task made it | `o3` | a set: one time that an instrument was put in use, or dropped |
| `c7` | a call: one start of the `run` of an instrument | `k1` | a wake: a program of an instrument asked for the keeper |

These ids count for themselves. Other records use some of the same letters and stay what they are: the ledger's counter would call the fifth task `t157`. An id has one spelling only (`t3.2`, never `t03.2`), because it becomes the name of a folder and of a git tag. An instrument has a name, and none that looks like an id.

### 14.2 New events

| Type | Required | Optional | By |
|---|---|---|---|
| `message.said` | `id`, `who` (`owner`, `keeper`), `text` | `result` (a version that was given to the owner), and with it `branch` or `folder`: where it is; for `who: owner` `instead_of`: the owner went back, and this stands in place of their message with this id, or of the goal (`g1`). What was said after that one is then not part of the talk any more; the records stay | owner for `who: owner`, else runner |
| `task.changed` | `id`, `state` (`open`, `running`, `ended`, `stopped`), `text`, `from` (a version) | `model`, `no_instrument`, `said` (the worker's last words, at most 4096 bytes), `why` | runner |
| `version.kept` | `id`, `task`, `commit`, `left_out` (paths) | `from` (absent for `t0`) | runner |
| `session.changed` | `id`, `role` (`keeper`, `worker`), `account`, `tool_version`, `state` (`started`, `ended`) | `task`, `model`, `effort`, `why` (what woke the keeper), `end` (`ended`, `limit`, `throttle`, `signed_out`, `failed`, `silent`, `stopped`, `interrupted` (the owner stopped the keeper alone), `lost`), `words` (the tool's own error), `wake_at`, `next_keeper` (who the keeper is from its next session on, in its own words: `claude-2/NAME@high`), `named_at` (when that was said) | runner |
| `instrument.set` | `id`, `name`, `state` (`in_use`, `dropped`), `text` (what it is, or why it is out of use) | | runner |
| `call.changed` | `id`, `instrument` (its name), `set`, `args` (at most 200 characters) | `task` (whose worker called it; without one the keeper did), `version`, `line`, `end` | runner |
| `keeper.woken` | `id`, `instrument`, `text` (at most 200 characters) | `call` (without one the service said it) | runner |

A call without `end` runs. `end` is `ended`, or begins with `failed`, `stopped: ` or `cut off: ` ([03](03-pack-interface.md#134-calls)). `line` is the last line that it printed, or of its errors when it failed, at most 200 characters. What it printed is in its folder and never in the ledger.

```json
{"type":"message.said","by":"runner","data":{"id":"n4","who":"keeper","text":"The export works.","result":"t3.2","branch":"hx/csv-export"}}
{"type":"task.changed","by":"runner","data":{"id":"t3","state":"open","text":"Write the export.","from":"t0","model":"claude"}}
{"type":"version.kept","by":"runner","data":{"id":"t3.2","task":"t3","from":"t0","commit":"4a4a","left_out":["node_modules/"]}}
{"type":"session.changed","by":"runner","data":{"id":"w7","role":"worker","task":"t3","account":"claude-1","tool_version":"<version>","state":"ended","end":"limit","words":"<the tool's words>"}}
{"type":"instrument.set","by":"runner","data":{"id":"o3","name":"bench","state":"in_use","text":"Counts the checks that pass."}}
{"type":"call.changed","by":"runner","data":{"id":"c7","instrument":"bench","set":"o3","task":"t3","version":"t3.2","args":"--fast","line":"41 of 44 checks pass","end":"ended"}}
{"type":"keeper.woken","by":"runner","data":{"id":"k1","instrument":"queue","text":"the machine is free"}}
```

- Every event carries all its required fields, so each can be read alone. An optional field that is absent keeps its value; `null` clears it.
- An event with `at`, `started_at` or `ended_at` among its own fields is refused: the ledger stamps them.
- An account is named by hx's own id (`claude-1`), never by the name it has at the vendor.
- A text stays in the event even above the 4 kB of section 5.1: it is the owner's or the keeper's own words, and the window reads them all.

### 14.3 The view

No new table. A record is one row of `state` with the key `keeper:<type>:<id>`, for example `keeper:task.changed:t3`: the fields of each event laid over the row that is there, plus `at`, the time of the last event. A session and a call have `started_at`, from their first event, and `ended_at` too.

**No version is the best one.** hx does not know what a result means, so it compares none. The history of the instruments is the list of their sets, and the newest set of a name counts; the files of each are in `instruments/<id>/`.
