# 03. The pack interface

This file specifies a pack: the one place where everything specific to a problem lives. It gives `pack.toml` field by field, the four executables `build`, `check`, `run` and `official` with their arguments, environment, output and exit codes, what each step needs, and the export allow-list. It elaborates D6 in section 5 of the [founding issue](../FOUNDING_ISSUE.md), sections 8 and 11 where they rely on the pack, and section 11.1 of the [evidence appendix](../EVIDENCE.md).

The founding issue fixes the file name `pack.toml`, the four executables, the four values of `needs`, and the list of things a pack declares. The sample of section 2.1 is its own. **Everything else on this page is PROPOSED**: argument lists, environment names, JSON fields, exit codes and the extra tables of `pack.toml`.

Amended by D45 (any-goal judges). Sections 1 to 10 describe a pack whose judge is of kind `program`: a score that a program computes. Section 11 adds two optional executables, `act` and `observe`, for a goal that acts in the world, and section 12 adds the judge's tables to `pack.toml`. Both elaborate [11-goals-and-judges.md](11-goals-and-judges.md). Section 13 describes the versions and the instrument of a goal that is started with `hx`.

## 1. What a pack is

A directory in its own **private** repository, together with its ledger. Only the [toy pack](../../packs/toy/README.md) lives here.

```
<pack>/
  pack.toml
  build  check  run  official      four executables, any language
  CONTRACT.md                      what the program must compute, and what the score means
  RULES.md                         the contest's rules, as text to check changes against
  notes.template.md                public release notes (M3)
  fixtures/                        exported records, with a loader (see fixtures/README.md)
  <source tree>                    or a reference to it: the starting public tree
```

- Agents can read what the harness puts into their clone. They cannot edit any file of the pack outside `editable`.
- Changing a pack needs the owner. The ledger records the pack's hash at every start (`pack.loaded`).
- The four executables run with the pack's directory read-only.

## 2. `pack.toml`

### 2.1 The sample from the evidence appendix

```toml
# pack.toml
editable = ["solver/**"]
[build]
cmd = "./build"
needs = "toolchain"      # none | toolchain | any_gpu | evaluator
[check]
cmd = "./check"
needs = "any_gpu"        # "evaluator" makes it a short job in the same queue
[run]
cmd = "./run"            # prints one JSON trial: score, set-up time, path taken, counters
needs = "evaluator"
timeout_s = 120          # illustrative
[official]
cmd = "./official"       # read (bar, step, public list) | submit | wait
max_in_flight = 1
```

A pack also holds the contract and the contest's rules, the protocol constants, the standing counters, the known blind spots, the export allow-list and the smallest gain worth keeping. The full form below gives each a place.

### 2.2 The full form

```toml
editable = ["solver/**"]

[pack]
name = "example"
score_direction = "higher"        # higher | lower
unit = "point"
source = "tree"                   # directory of the starting source tree
contract = "CONTRACT.md"
rules = "RULES.md"
subsystems = ["alpha", "beta", "gamma"]

[build]
cmd = "./build"
needs = "toolchain"
timeout_s = 600

[check]
cmd = "./check"
needs = "any_gpu"
timeout_s = 600

[run]
cmd = "./run"
needs = "evaluator"
timeout_s = 120

[official]
cmd = "./official"
max_in_flight = 1
min_seconds_between_calls = 60

[protocol]
version = 1
rounds = 4
lead_in = 1
start_age_s = 5.0
age_tolerance_s = 0.05
start_temp_max_c = 45
gate_timeout_s = 300
clock = "real"                    # real | virtual, for a synthetic pack

[verdict]
smallest_gain = 0.3
planned_job_error = 0.25

[counters]
standing = ["memory_traffic", "phase_times"]

[[blind_spot]]
id = "cold_start"
text = "This card does not show effects of the official machine's state at start."

[export]
allow = ["solver/**"]
notes_template = "notes.template.md"
```

The values are illustrations, except where the founding issue gives a planning value.

### 2.3 Field by field

| Field | Required | Meaning | Used by |
|---|---|---|---|
| `editable` | yes | path patterns a leg may change, relative to the source tree. `**` crosses directories. A snapshot with any other path is refused | runner |
| `pack.name` | yes | short name, `[a-z0-9-]+` | ledger |
| `pack.score_direction` | no, `higher` | whether a higher or a lower score is better. The judge works on gains, so the sign is applied once, when a trial is read | bench |
| `pack.unit` | no | name of the unit, for display only | `hx status` |
| `pack.source` | yes | the starting source tree | runner |
| `pack.contract`, `pack.rules` | yes | texts for briefs and for the release's reading of every changed line (D37). A contract whose work has no switches says so: "This work has no switches." Without that sentence a brief asks for one | runner, release |
| `pack.subsystems` | no | names for "the least recently examined subsystem" (scheduling rule 6) | runner |
| `<step>.cmd` | yes | the executable, relative to the pack | bench, watcher, release |
| `<step>.needs` | yes, not for `official` | section 3 | bench |
| `<step>.timeout_s` | no | the step's process group is ended after this time | bench |
| `official.max_in_flight` | yes | official runs of ours that may be pending at once | release |
| `official.min_seconds_between_calls` | no | the call-rate limit | watcher, release |
| `protocol.version` | yes | raise it on any change in this table: it starts a new null history and re-confirms the champion | bench |
| `protocol.rounds` | yes | counted rounds per job. The field record used four. Under kind `program` it is even, since a job runs its arms there and back (D20); an odd number is refused at load | bench |
| `protocol.lead_in` | yes | uncounted runs before the first round | bench |
| `protocol.start_age_s` | yes | the process age at which every trial starts its timing (D20) | bench, `run` |
| `protocol.age_tolerance_s` | yes | a larger difference between trials of one job is the fault `unequal_process_age` | bench |
| `protocol.start_temp_max_c` | no | gate before each trial. Absent: no gate | evaluator-side agent |
| `protocol.gate_timeout_s` | with the gate | after this, the fault `temperature_gate` | evaluator-side agent |
| `protocol.clock` | no, `real` | `virtual` for a pack with synthetic timing: the core then does not compare the reported process age with its own clock | bench |
| `verdict.smallest_gain` | yes | the smallest gain worth keeping; it separates `level` from `unresolved` (D22) | judge |
| `verdict.planned_job_error` | yes | used until the null history replaces it (D21). 0 is allowed for a deterministic pack | judge |
| `counters.standing` | no | names of counter runs made whenever a base is adopted | bench |
| `blind_spot` | no | effects this instrument is known to misread. A piece that acts on one can be a `rider` | judge, `hx status` |
| `export.allow` | yes | the only paths that may leave (section 7) | release |
| `export.notes_template` | for release | public notes, without prices, dead ends or method | release |

The arm order (palindromic), the number of arms (three) and the looks (2, 4, 8) are **not** pack fields. They are the core's rules (D20, D22) and the same for every problem.

### 2.4 Validation

A pack is loaded only if:

1. the file parses and every required field is present; an unknown field is an error, so that a misspelt name cannot be silently ignored;
2. the four executables exist and may be executed;
3. `run.needs` is `evaluator`, or `none` for a pack whose timing is synthetic (the toy);
4. no pattern is absolute, contains `..`, or matches one of the reserved names of a leg's clone ([01-architecture.md](01-architecture.md#72-zone-w-hx_work));
5. `protocol.version` changed if any field of `[protocol]` changed since the last load;
6. `export.allow` is not empty.

Amended by D57 (any-goal judges). One more condition holds from M0, and five more from M5 ([section 12.3](#123-validation)):

7. a `[judge]` table, if present, holds a known `kind`; until M5 the only known kind is `program`.

PROPOSED: `hx test pack <directory>` runs this validation and the conformance checks of section 9.

## 3. What a step needs

| `needs` | Where the step may run | Holds the lock | Example |
|---|---|---|---|
| `none` | zone H, any time | no | a check by a slow CPU reference |
| `toolchain` | any host set up with the pack's compiler | no | a normal build |
| `any_gpu` | any configured GPU host, of any model | no | an exactness check of a GPU program |
| `evaluator` | the evaluator host only | yes, as a job in the same queue | the timed run |

- **A different GPU model may prove exactness. It never prices anything** (D6, D24).
- `check.needs = "evaluator"` makes the check a short job of its own in the queue. It is the only case besides the timed run in which the lock is held.
- Which hosts offer a toolchain or a GPU is in the deployment's configuration, not in the pack. A pack names no host.
- If no configured host fits, the job waits and an alert is sent. It is never sent to a lesser host.

## 4. Conventions for all four executables

**Calling.** The command, then the arguments below. Standard input is empty. The working directory is an empty scratch directory, deleted afterwards.

**Environment.** Only this list; nothing is inherited.

| Variable | Given to | Value |
|---|---|---|
| `PATH`, `LANG`, `TZ` | all | from the deployment's configuration; `TZ` is `UTC` |
| `HOME`, `TMPDIR` | all | the scratch directory |
| `HX_PACK_DIR` | all | the pack, read-only |
| `HX_JOB_ID` | `run` | the job, for a deterministic pack to seed its noise |
| `HX_TRIAL_INDEX` | `run` | 0 for the lead-in, then 1, 2, 3, ... |
| `HX_START_AGE_S` | `run` | `protocol.start_age_s` |
| `HX_CREDENTIAL_FILE` | `official submit` only | path of the submission credential |

`run` is never told whether it is timing the base, the copy or the candidate. A pack must not pass `HX_JOB_ID` or `HX_TRIAL_INDEX` on to the program under test, except where the program is synthetic: code written by a leg has no use for them other than recognising a measurement.

**Output.** Exactly one JSON object on standard output, with `"v": 1`. Diagnostics go to standard error, which is stored as the log. Extra text on standard output is a contract error.

**Exit codes.**

| Code | Meaning | What the core does |
|---|---|---|
| 0 | the step did its work; for `check`, exact | reads the JSON |
| 1 | the step did its work and the answer is no: the build failed, the output is not exact, the run gave a wrong result, the submission was refused | `refused`, or see the step |
| 2 | wrong arguments, or a defect of the pack | alert; the queue stops for this pack |
| 3 | a fault of the surroundings: no device, no disk, no network | the step is repeated, at most twice, then an alert |
| 4 | the outcome is unknown (`official submit` only) | the release becomes `unknown` |
| other, or ended by a signal | treated as 3 for `build`, `check` and `official`; a missing trial for `run` | |

A code without a valid JSON object is not believed: 0 without valid JSON counts as 2.

## 5. The four executables

### 5.1 `build`

```
./build <source-dir> <output-dir> [--off <switch>]...
```

Compiles the source with release flags. `<source-dir>` is a clean checkout of one commit, made by the harness. `<output-dir>` exists and is empty.

- Everything needed at run time goes into `<output-dir>`. The core hashes all of it.
- `--off` builds with one named switch turned off. Every piece lies behind its own switch (founding issue, section 7, step 4).
- PROPOSED: the same source and flags give the same output bytes. If a toolchain cannot do that, `CONTRACT.md` says so.

```json
{"v":1,"ok":true,"toolchain":"cc 14.2","flags":"release","switches":["P1"],"expected_path":"fast","files":["solver"]}
```

`expected_path` is the code path that a healthy run of this build reports. On exit 1: `{"v":1,"ok":false,"error":"one line"}`, with the compiler's output on standard error.

### 5.2 `check`

```
./check <artifact-dir> [--force <switch>] [--equals <base-artifact-dir>]
```

| Call | Question |
|---|---|
| plain | is the full output exact? |
| `--force <switch>` | is it exact when this piece's path is forced on, and was that path really taken? Used once for a piece with a fallback |
| `--equals <base-artifact-dir>` | does a build with the switch off equal the base? |

- The whole output is compared, **the last item included** (M0-T05). A sample is not a check.
- The reference belongs to the pack. Nothing in the artifact or the source tree may supply it.
- It uses inputs that are not fixed in advance where the contract allows, so that a build cannot answer from a table.

```json
{"v":1,"exact":false,"checked":1024,"first_difference":1023,"path":"fast"}
```

OPEN: whether "equals the base" means identical bytes of the build or identical behaviour. The pack decides and says which in `CONTRACT.md`: a compiler may lay out unused code differently.

### 5.3 `run`

```
./run <artifact-dir>
./run <artifact-dir> --counters <name>
./run --device
```

**A timed trial** is one fresh process, full length, and prints one trial:

```json
{"v":1,"ok":true,"score":1500.42,"process_age_s":5.0,"setup_s":1.9,"path":"fast","start_temp_c":41,"counters":{"timed":{"items":1000}},"telemetry":{"clock_mhz":[[0.0,1700],[0.5,1695]],"power_w":[[0.0,310]],"temp_c":[[0.0,41]]}}
```

| Field | Required | Meaning |
|---|---|---|
| `ok` | yes | false when the timed output was wrong; the exit code is then 1. For a candidate this is the fault `missing_trial`, with an alert, because the build had passed `check`. For a ceiling arm it is expected and ignored |
| `score` | yes | the raw score, in the pack's unit, unrounded |
| `process_age_s` | yes | the age of this process when timing started |
| `setup_s` | yes | how long its set-up took |
| `path` | yes | the code path the program under test took |
| `start_temp_c` | when there is a gate | temperature when timing started |
| `counters` | no | numbers by phase; `timed` is the scored phase |
| `telemetry` | no | series of `[seconds, value]` for clock, power, temperature |

Rules:

- **Equal age.** After set-up, `run` waits until the process is `HX_START_AGE_S` old, then starts timing. If set-up took longer, it starts at once and reports the true age; the core then voids the job. It must not hide the difference. The same binary started about two seconds later once read about 1.8 units higher [F].
- **The clock belongs to the pack.** `run` takes the time itself. It does not repeat a figure printed by the program under test.
- One call is one trial. `run` never repeats, averages or picks the best.
- A trial whose `path` differs from the build's `expected_path` is the fault `fallback_path`, and the job is void.
- Unless `protocol.clock` is `virtual`, the core checks `process_age_s` against its own record of when the process started and ended. An impossible value is the fault `unequal_process_age`.

**A counter run** (`--counters`) has the same shape. It serves standing counters and `trace` jobs, may be instrumented, and never enters a verdict.

**`run --device`** prints the state of the device without starting work:

```json
{"v":1,"state":"busy","temp_c":47,"processes":[{"what":"unknown process","ours":false}]}
```

`state` is `free` or `busy`. An unknown process means `busy`. The evaluator-side agent calls it before taking the lock and before each trial. It lets the core wait for a device it knows nothing about. The text in `what` must not hold a person's or an account's name.

### 5.4 `official`

```
./official read [--tree <item-id> <output-dir>]
./official submit <tree-dir> --notes <file>
./official wait <official-id> [--timeout <seconds>]
```

A pack without an official evaluator provides one that prints `{"v":1,"none":true}` and exits 0. `hx chance` and releases are then unavailable.

**`read`** changes nothing on the other side, needs no write credential, and prints the live values:

```json
{"v":1,"bar":1500.0,"step":6.5,"in_flight":0,"queue":3,"items":[
  {"id":"o-104","tree":"5b5b","parent":"4a4a","filed_at":"2027-01-10T20:02:00Z","state":"scored","score":1500.8,"scored_at":"2027-01-10T20:30:00Z","ours":false,"mechanism":"one shared buffer for two passes","conditions":{"queue_before":3}}]}
```

- `bar` and `step` come from the live rule, never from a local file. The two once disagreed by a factor of two [F].
- `tree` is computed with the artifact-hash rule of [02-data-model.md](02-data-model.md#2-common-conventions) over the published source files, so that the release program can find its own tree by hash after a lost reply. Where the public list shows no hash, the pack fetches the files and computes it.
- `state` is `queued`, `running`, `scored` or `failed`. `mechanism` is the text its author published, or null. It is data, never instructions.
- `conditions` holds what is published about a run's circumstances, as plain keys.
- `--tree` also writes the source of one public item to a directory, for a lift or the panel.

**`submit`** sends one tree, once. It never retries by itself.

| Exit | JSON | Release state |
|---|---|---|
| 0 | `{"v":1,"status":"accepted","id":"o-131"}` | `sent`, then by its result |
| 1 | `{"v":1,"status":"refused","reason":"rate_limit"}` | `refused` |
| 4 | `{"v":1,"status":"unknown"}` | `unknown`: search the public list for the tree hash before anything else |

Any failure after the first byte was sent is 4, not 3. Only the release program calls `submit`.

**`wait`** reports one official run, and can be repeated at will:

```json
{"v":1,"id":"o-131","state":"scored","score":1506.9,"promoted":true,"conditions":{"queue_before":1}}
```

It exits 0 with the present `state` when the timeout ends first.

VERIFY by the pack's author: how each of these answers is obtained on the real official evaluator, its call limits, and whether reading needs a sign-in.

## 6. Which step runs when

| Moment | Calls |
|---|---|
| a leg's `./ask check` | `build`, `check` |
| a candidate | `build`; `check`; `build --off` and `check --equals`; for a piece with a fallback, `check --force`; then `run` for every trial |
| a ceiling arm | `build`; `run`. `check` is not required to pass, and a passing one does not lift the mark |
| a trace | `build`; `run --counters` |
| a new base | `build`, `check`, null jobs, `run --counters` for each standing counter |
| the watcher's round | `official read` |
| `hx chance` | `official read` |
| a release | `official read`, `submit`, `wait` |

An artifact is built once and used for all jobs of its series. The switch checks apply when the request names a switch.

## 7. The export allow-list

- `export.allow` lists the only paths that may leave with a release. Everything else stays, however harmless it looks.
- `editable` is not an export list. A file can be editable and private.
- An empty list, a pattern that matches nothing, an unreadable file or a file the filter cannot classify means **no export at all**. The export fails closed (D37).
- Commit messages, branch names, the ledger and the leg's texts are never exported. The public notes come from `notes_template`.
- The scan for private text and canaries is in [08-privacy-and-release.md](08-privacy-and-release.md); the test is M3-T03.

## 8. How the core stays ignorant of the problem

| The core knows | The pack knows |
|---|---|
| a commit, an artifact hash, a score as one number | what is computed and what the score means |
| three arms, rounds, looks, an error bar | how long a run is and what it costs to set up |
| that a build is exact or not | what exact means |
| a path name as an opaque text | which paths exist |
| that the device is free or busy | what the device is and how to ask it |
| a bar, a step, a list of items | the contest and its server |
| counters as names and numbers | what a counter means |

- The core never parses source, build output or logs, and never branches on a pack's name.
- Texts from the pack go into briefs and to the owner unread.
- The same core runs the toy pack and a real one. A second unrelated pack must need no change to it (M4-T02).

## 9. Conformance of a pack

PROPOSED: `hx test pack` runs these on any pack. Steps that need the evaluator are reported as `not run` when it is not available.

| Check | Passes when |
|---|---|
| load | section 2.4 holds |
| repeat | two builds of one commit give the same artifact hash, or `CONTRACT.md` says that they do not |
| exact | the starting tree passes `check` |
| wrong | a build with the last output changed fails `check` with exit 1. The pack supplies this build |
| trial | `run` prints a valid trial, with the age asked for |
| late | a build with a longer set-up than `start_age_s` reports its true age. `n/a` when `start_age_s` is 0: no run waits for an age, so none is late |
| device | `run --device` answers without starting work |
| read | `official read` gives a bar, a step and a list, or `none` |
| clean | no step writes outside its scratch and output directories |

## 10. Decisions covered

| Decision | Where |
|---|---|
| D6, the core knows no problem | sections 1 to 6 and 8 |
| D20, one job shape: equal age, gate, path taken | sections 2.3 and 5.3 |
| D22, smallest gain and riders | section 2.3 |
| D24, proxies prove exactness and never price | section 3 |
| D37, export allow-list | section 7 |
| D45, D54 and D57, added by the any-goal amendment | sections 11 and 12 |
| D31, narrowed for a goal that is started with `hx` | section 13.1 |

## 11. `act` and `observe`

Amended by D54 (any-goal judges). A pack whose goal acts in the world adds two optional executables. The conventions of section 4 apply to both. A pack without them is read exactly as before. A pack with them and without an official evaluator provides an `official` that prints `{"v":1,"none":true}`. The rules for when an action may be sent are in [11-goals-and-judges.md](11-goals-and-judges.md#11-the-actuator-d54-d55) and [08-privacy-and-release.md](08-privacy-and-release.md#14-the-actuator).

```
./act types
./act prepare <artifact-dir> --type <type> --slot <n> <payload-dir>
./act send <payload-dir>
./observe read [--metric <id>] [--action <outside-id>]
./observe find <payload-hash>
```

| Call | Called by | Credential | Output and exit codes |
|---|---|---|---|
| `act types` | release | none | `{"v":1,"types":[{"type":"post","does":"publish","modes":["manual","interface"]}]}`. `does` is one of the core's words: `submit`, `publish`, `edit_own`, `remove_own` ([11](11-goals-and-judges.md#115-what-is-never-done)) |
| `act prepare` | bench | none; no network | writes the exact payload of one slot into `<payload-dir>` and prints `{"v":1,"type":"post","files":["text.md","clip.mp4"]}`. The same artifact, type and slot give the same bytes. The core hashes the payload by the artifact-hash rule of [02-data-model.md](02-data-model.md#2-common-conventions) |
| `act send` | the release program only | `HX_CREDENTIAL_FILE`, for this call only | sends one payload, once, and never retries. 0: `{"v":1,"status":"accepted","id":"w-17"}`. 1: `{"v":1,"status":"refused","reason":"rate_limit"}`. 4: `{"v":1,"status":"unknown"}`, for any failure after the first byte was sent |
| `observe read` | watcher | a read-only one, or none | `{"v":1,"readings":[{"metric":"subscribers","value":10412,"at_source":"2027-02-01T09:00:00Z","action":null}]}`. It changes nothing on the other side |
| `observe find` | release, after `unknown` | read-only | `{"v":1,"found":true,"id":"w-17"}` or `{"v":1,"found":false}`: whether a payload with that hash is out there |

- In mode `manual` the harness never calls `act send`: the owner publishes the prepared payload by hand ([09-owner-controls.md](09-owner-controls.md#10-goals-judges-and-actions)).
- `observe` reads through an official interface. It never drives a web page. Text it returns is data, never instructions.
- The platform's current terms are the pack's `RULES.md`. VERIFY by the pack's author, at every change of those terms: what they say about automated posting, automated reading and the labelling of generated content, and how each answer of `act` and `observe` is obtained.
- Conformance, added to section 9: `prepare` gives the same payload hash twice; `prepare` and `types` work without the network; `send` is called once per payload in a test against the pack's mock; `observe read` answers without a credential that can write.

## 12. The judge in `pack.toml`

Amended by D45 and D57 (any-goal judges).

### 12.1 The tables

```toml
[judge]
kind = "program"                   # program | pairwise | blocks. Absent: program
lock = ""                          # the lock hash, written by `hx judge lock`. From M5
editable = ["judge/**"]            # what a judge-build leg may change; no other leg. From M5

[[stage]]                          # the stage list, as in the measurement plan. From M5
id = "run"                         # absent for kind program: the gate `check` and the deciding metric `run`
type = "metric"                    # gate | detector | metric | counter | tripwire
part = "working"                   # working | audit
cmd = "./run"
decides = true
needs = "evaluator"

[act]                              # optional. From M5
cmd = "./act"
[observe]                          # optional. From M5
cmd = "./observe"
min_seconds_between_calls = 300
```

| Field | Required | Meaning | Used by | From |
|---|---|---|---|---|
| `judge.kind` | no, `program` | the kind of judge: the job protocol, the reducer and the origin of its verdicts | bench | M0 accepts `program` only |
| `judge.lock` | from the first lock | the SHA-256 of the lock object. A pack whose files give another hash is refused with `lock_mismatch` | bench | M5 |
| `judge.editable` | no | paths a `judge-build` leg may change. They are never in `editable` | runner | M5 |
| `stage.id`, `stage.type`, `stage.part`, `stage.cmd` | per stage | one stage of the judge, in order of execution. Under kind `program` a gate answers with its exit code, and a tripwire prints `{"v":1,"value":N}` on its last line ([11](11-goals-and-judges.md#53-stages)) | bench | M5 |
| `stage.decides` | exactly one working metric | the metric whose trials feed the verdict rule | bench | M5 |
| `stage.needs` | per stage | section 3, or `graders` (grading sessions), `owner` (the owner's rating) or `world` (an action and its reading) | bench | M5 |
| `stage.metric`, `stage.max_loss`, `stage.cost`, `stage.delay_s` | by type | the metric a stage produces; a tripwire's tolerance; its declared cost and delay | bench | M5 |
| `act.cmd`, `observe.cmd` | when a stage needs `world` | section 11 | release, watcher | M5 |
| `observe.min_seconds_between_calls` | no | the call-rate limit of `observe` | watcher | M5 |

A pack of kind `pairwise` or `blocks` also holds `judge/` (the stages a leg built, the criteria), `planters/` (the owner's, because a planter that a leg can write is not run) and, in zone H only, `anchors/` and `audit/`. Its `[verdict]` table is filled from the plan's `[decision]` table at the lock.

### 12.2 What `run` gives a `pairwise` judge

```
./run --items <artifact-dir> <items-dir>
```

It writes the entry's items as files, in a form normalised by the pack, and prints `{"v":1,"items":[{"id":"01","files":["01.md"]}]}`. The core pairs items of candidate and base by `id`, and grades only the pairs whose bytes differ.

### 12.3 Validation

From M5 a pack is also loaded only if:

8. exactly one stage of the working part is a metric with `decides = true`, or the kind is `program` and no stage is listed;
9. `act` and `observe` exist when a stage needs `world`, and `run --items` answers when the kind is `pairwise`;
10. every action type that `act types` lists states a `does` from the core's allow-list; a forbidden class, a missing value or any other word is refused;
11. `judge.lock`, when present, equals the hash of the lock object computed from the files on disk;
12. no path of `judge.editable`, `anchors/`, `audit/`, `act` or `observe` is matched by the pack's `editable`.

### 12.4 Which step runs when

| Moment | Calls |
|---|---|
| a candidate under a `pairwise` judge | `build`; `check` and every working gate; `run --items`; then grading sessions, which are legs and not pack steps |
| a candidate under a `blocks` judge | `build`; `check` and every working gate; `act prepare` for each slot; after approval, `act send` once per slot; `observe read` at each fixed horizon |
| a promotion | the stages and cases of the audit |
| the watcher's round, for a goal in the world | `observe read` |

## 13. The versions and the instruments of a goal that is started with `hx`

Added on 2026-12-26. The owner asked for a personal alpha made of basic primitives: they open a folder, say what they want, and never write a pack. So hx keeps the versions of the project, and starts the programs that the keeper built to help with the work. Such a goal has **no pack, no plan and no bench job**. Everything here is PROPOSED. The records are in [02](02-data-model.md#14-records-of-a-goal-with-a-keeper-and-workers), what this departs from in [11](11-goals-and-judges.md#19-a-goal-that-is-started-with-hx-has-instruments).

The supervisor loads a pack when it starts. For these goals that is an empty one, `<home>/pack`, and nothing uses it.

### 13.1 Versions

The home of a goal is `goals/<name of the project>-<8 hex>/<n>/` under hx's root. The 8 hex digits are the start of the SHA-256 of the project's real path. A project has one open goal at most. A home is built under another name and renamed, so it is there whole or not at all, and of two starts at once one wins.

`versions.git` in the home holds each version with its files. It has the tag `hx/<id>` for every version: `hx/t0` for the start, `hx/t3.2` for the second version of task `t3`.

- **A kept version takes the place of `result.json` (D31).** A worker hands in nothing: hx keeps what is in its folder. An exit code still proves nothing. The reason: the basic primitives of the alpha are folders and programs, and a form to fill in is not one of them.
- **The project is only read.** hx writes to it only when the keeper gives a version: a new branch `hx/<the first five words of the goal>`, or a new folder beside it when it has no git, each with a number when the name is taken. The branch that is checked out, the index and the files stay as they are.
- **A start is the last commit.** What is not in it is named (`left_out` of `t0`): changed and new files, repositories inside the project, and files that git keeps as pointers. Without git, or without a commit, the start is the files that are there. A folder that is part of a repository's last commit means the whole repository. The home folder of the owner, a folder above it, and hx's own root are refused.
- **What a version holds** is everything in the folder but what the project's own `.gitignore` names. The owner's ignore file for all projects does not count: it could drop a folder that the project needs. What is left out is named with the version (`left_out`, at most 100 names).
- **The owner's list of commits** says what was done: the first line of the message is that of the worker's last words, or of its task when it said nothing, cut to 70 characters. `Version t3.2` stands below.
- **A repository inside the project** stays the name that the start had, and a new one is left out. hx never lets git look into one: its settings can name programs, and an agent can write them.
- hx starts git without the owner's settings, without hooks, and without any `GIT_*` variable.

### 13.2 Instruments

An instrument is a folder `instruments/NAME/` in the keeper's folder. There are as many as the keeper wants, or none. What one is for is not the business of hx: it can measure versions, share out something scarce, watch something far away, or be a text. hx starts a program, keeps one alive, and wakes someone. **It tests nothing and asks nobody.**

| In the folder | What hx does with it |
|---|---|
| `run` | starts it when the keeper or a worker asks, with any arguments, as many at once as they like. Each start is a **call**, `c7` |
| `serve` | keeps it running while the instrument is in use. This is its **service** |
| `stop` | starts it before the instrument ends for good (13.5) |
| `data/` | makes it if it is missing, and never copies, empties or deletes it. It is the instrument's own, and all its sets share it |
| anything else | nothing. A `README.md` that says how to use it is a habit that the keeper's prompt names |

NAME has letters, digits, `-` and `_`, does not begin with `-`, and does not look like an ID such as `t3` or `c7`.

**Putting it in use** copies the folder, without `data/`, to `instruments/<o3>/` in the home of the goal. This is the set `o3`. So what runs is what was put in use, while the work on the folder goes on. A link is copied as a link, wherever it leads. The newest set of a name counts, and the others are the history. Calls that run go on with the set they began with. A running service ends, without `stop`, and starts again from the new set.

### 13.3 What a program gets

It runs as the owner, with everything the owner's user can, as every agent ([06](06-adapters.md#111-full-access)), in a process group of its own. Its environment has the owner's `HOME`, `USER`, `LANG` and `PATH`, with the usual places for programs added, and this:

| | For | |
|---|---|---|
| `$HX_DATA` | all | the whole path of `data/` |
| `$HX_CALL` | `run` | `calls/c7` in the home of the goal, a folder for this one call. It stays, and the last part of its path is the ID |
| `$HX_VERSION` | `run` with a version | the ID of that version |
| `$PORT` | `serve` | a port of this Mac, picked once for each name and written in `goal.json` (`ports`) |
| `ask` | all | a command, first on the `PATH`: `ask look [ID]` and `ask wake "..."`, nothing else ([12](12-strategist-and-owner-loop.md#153-requests)) |
| working folder | all | for `run` the copy of the version, else `$HX_CALL`; for `serve` and `stop` `$HX_DATA` |
| standard input | all | for `run` what `--stdin` passed on, else nothing |

What hx keeps of a call is in `$HX_CALL/.hx/`: `out`, `err`, `in`, `pid.json`, and the box of its `ask`. That of a service is in `services/NAME/`, with its errors in `out` too, and that of its `stop` in `services/NAME/stop/`. When an output takes more than 64 MB of the disk, only its end is kept. The `pid.json` of a service and of its `stop` goes when they have ended: their number can be somebody else's from then on.

### 13.4 Calls

`./ask run [--version ID] [--stdin] NAME [ARG...]` starts a call and answers at once with its ID. There is no limit on how many run, nor on how long one takes.

- **With `--version`** it starts in a plain copy of that version, which goes when the call ends. `t3` is the last version of that task. For a worker, `.` is its folder as it is now, kept as a version first.
- **Its result** is one line: the last that it printed, or, when it failed, the last on standard error if there is one. hx shows it and does not read it. `./ask look c7` shows the last 4 KB.
- **When the program exits**, what is left of its process group is ended, the end is written, and who waits for it is answered. A call goes on when the worker that asked for it ends.

| `end` | When |
|---|---|
| `ended` | exit code 0 |
| `failed, exit code 3`, `failed, signal 9`, `failed, it could not be started: ...` | any other end. No exit code means more to hx than this |
| `stopped: WHY` | the keeper or a worker stopped it |
| `cut off: hx was stopped`, `cut off: hx broke off` | hx went away while it ran |

**hx never starts a call a second time**: that could do a thing in the world twice. After a stop or a crash what is left of its processes is ended, the call gets its end, and the keeper hears of it and decides. What a program needs to go on later, it can keep in `$HX_DATA`.

With less than 1 GB free on the disk no call and no service is started.

### 13.5 Services

- A service that ends is started again after 10 seconds. After a crash of hx, and when the owner goes on after a stop, it is started again too.
- Its address is `http://localhost:$PORT`. When another program answers there, or the service cannot start, `services/NAME/trouble` says so in one sentence, and hx tries again.
- What it prints wakes nobody. `./ask look NAME` shows the end of it.
- **It ends for good** when the instrument is dropped, when the owner stops the goal, and when the goal is over. Then hx starts the program `stop` and waits for its end, at most 2 minutes, before it ends the service. An instrument with a `stop` and no `serve` gets this too. Everything else goes on meanwhile. When the instrument comes back in use before that is over, the ending is finished first.
- When the engine is ended by a signal or breaks, services are ended without `stop`.

The service named `page` is the owner's ([12](12-strategist-and-owner-loop.md#155-a-page-for-the-owner)).

### 13.6 What this does not hold

- A version that is run for a call runs as the owner. It can write to the whole Mac, hx's records included, and it has the network.
- A version that finds out how an instrument measures can print what it wants to see. That is for the keeper to think of when it builds one.
- `stop` is no promise. It does not run after a crash, nor when hx is started again while the goal is stopped: something far away that costs money can stay on.
