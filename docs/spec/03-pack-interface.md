# 03. The pack interface

This file specifies a pack: the one place where everything specific to a problem lives. It gives `pack.toml` field by field, the four executables `build`, `check`, `run` and `official` with their arguments, environment, output and exit codes, what each step needs, and the export allow-list. It elaborates D6 in section 5 of the [founding issue](../FOUNDING_ISSUE.md), sections 8 and 11 where they rely on the pack, and section 11.1 of the [evidence appendix](../EVIDENCE.md).

The founding issue fixes the file name `pack.toml`, the four executables, the four values of `needs`, and the list of things a pack declares. The sample of section 2.1 is its own. **Everything else on this page is PROPOSED**: argument lists, environment names, JSON fields, exit codes and the extra tables of `pack.toml`.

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
| `pack.contract`, `pack.rules` | yes | texts for briefs and for the release's reading of every changed line (D37) | runner, release |
| `pack.subsystems` | no | names for "the least recently examined subsystem" (scheduling rule 6) | runner |
| `<step>.cmd` | yes | the executable, relative to the pack | bench, watcher, release |
| `<step>.needs` | yes, not for `official` | section 3 | bench |
| `<step>.timeout_s` | no | the step's process group is ended after this time | bench |
| `official.max_in_flight` | yes | official runs of ours that may be pending at once | release |
| `official.min_seconds_between_calls` | no | the call-rate limit | watcher, release |
| `protocol.version` | yes | raise it on any change in this table: it starts a new null history and re-confirms the champion | bench |
| `protocol.rounds` | yes | counted rounds per job. The field record used four | bench |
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
| late | a build with a longer set-up than `start_age_s` reports its true age |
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
