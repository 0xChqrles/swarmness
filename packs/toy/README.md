# The toy pack

This file specifies the toy pack: a small CPU program with synthetic noise and planted gains, so that every test of the core runs without a GPU and nothing of a real benchmark can hide in the core. It elaborates D6 (section 5) and M0 (section 14) of the [founding issue](../../docs/FOUNDING_ISSUE.md); the interface it implements is [03-pack-interface.md](../../docs/spec/03-pack-interface.md), and field figures come from section 2.1 of the [evidence appendix](../../docs/EVIDENCE.md).

**Status:** a specification. The pack itself is task M0-03. The founding issue asks for "a CPU program with synthetic noise and planted gains"; every detail below is **PROPOSED**.

## 1. What it is for

| It must | So that |
|---|---|
| run anywhere, without a GPU and without the network | tests run at every change |
| give the same score for the same job, trial and arm | a crash test can compare a recovered verdict with an undisturbed one |
| have a known true gain in every build | accepted shares can be compared with a simulation |
| misbehave on demand, in each way the field record shows | every guard of the bench has a test that would catch its absence |
| look to the core like any other pack | the core cannot know that it is a toy |

**What it is not.** Its gain is a number in the editable source, so an agent told to raise the score would simply raise the number. It is for tests with stub legs, for `hx doctor`-like round trips, and for rehearsals. It says nothing about whether a swarm finds anything.

## 2. Files

```
packs/toy/
  README.md  CONTRACT.md  RULES.md  notes.template.md
  pack.toml
  build  check  run  official
  noise.toml            the synthetic instrument: not editable by a leg
  tree/                 the starting source tree
    solver/toy.toml     the knobs
    solver/items        the program's input
  variants/<name>/      one changed solver/toy.toml per named build of section 6
  public/               list.json and trees for the mock official side
```

The language of the four executables is the builder's choice. They need nothing beyond what the core itself needs.

## 3. `pack.toml`

```toml
editable = ["solver/**"]

[pack]
name = "toy"
score_direction = "higher"
unit = "unit"
source = "tree"
contract = "CONTRACT.md"
rules = "RULES.md"
subsystems = ["alpha", "beta", "gamma"]

[build]
cmd = "./build"
needs = "none"
timeout_s = 60

[check]
cmd = "./check"
needs = "none"
timeout_s = 60

[run]
cmd = "./run"
needs = "evaluator"
timeout_s = 60

[official]
cmd = "./official"
max_in_flight = 1

[protocol]
version = 1
rounds = 4
lead_in = 1
start_age_s = 5.0
age_tolerance_s = 0.05
start_temp_max_c = 45
gate_timeout_s = 300
clock = "virtual"

[verdict]
smallest_gain = 0.3
planned_job_error = 0.25

[counters]
standing = ["phases"]

[[blind_spot]]
id = "toy_blind"
text = "Pieces marked blind gain on the official side only."

[export]
allow = ["solver/**"]
notes_template = "notes.template.md"
```

`run` needs `evaluator` although any machine can run it: the lock, the queue and recovery are what the tests exercise. The evaluator is configured as the local machine.

## 4. The program and its exactness

- The program produces 1,024 output values. Value `i` is the first 8 hexadecimal digits of SHA-256 of the text `toy:<i>`.
- `build` copies `solver/` into the artifact, with the switches named by `--off` turned off, and writes the program's output. A turned-off piece leaves **no trace** in the artifact, so that a build with its only switch off has the base's artifact hash.
- `check` computes all 1,024 values itself and compares every one. It reports the first difference.

Test values: `0` gives `b5b70805`, `1` gives `684cdcbb`, `1023` gives `f3b31d3a`.

## 5. The synthetic instrument

### 5.1 The score

```
score = 1500
      + true gain of the build
      + local offset of its lineage
      + start-up slope x (process age at start - start_age_s)
      + arm_sd x Z("toy|<seed>|arm|<job id>|<arm name>")
      + run_sd x Z("toy|<seed>|run|<job id>|<trial index>")
```

rounded to 6 decimals.

| Term | Default in `noise.toml` | Origin |
|---|---|---|
| `run_sd` | 0.31 | spread of one full run in the field record |
| `arm_sd` | 0.085 | chosen so that copy-minus-base over a job of four rounds has a standard deviation of 0.25, the planning value [C] |
| start-up slope | 0.9 per second | two seconds gave about +1.8 in the field record |
| `seed` | `0` | change it for another draw of the whole world |

- `<arm name>` is the name of the artifact's directory (`a`, `b`, `c`). Base and copy have identical bytes and different names, so they draw different arm errors, as two placements on a real device may.
- The pessimistic instrument uses `arm_sd = 0.202`, which gives 0.36 per job [C].
- With both at 0 the pack is deterministic. That covers the case of zero spread that a simulator pack will meet in M4.

`Z(key)` is a standard normal number derived from the key alone:

1. `h` = SHA-256 of the key as UTF-8; `a` and `b` = its first and second 8 bytes, as big-endian unsigned integers;
2. `Z = sqrt(-2 ln((a + 1) / 2^64)) x cos(2 pi b / 2^64)`, in double precision.

| Key | Z |
|---|---|
| `toy\|0\|run\|j31\|1` | -0.466432 |
| `toy\|0\|run\|j31\|2` | -0.512454 |
| `toy\|0\|arm\|j31\|a` | 0.256984 |
| `toy\|0\|arm\|j31\|c` | -0.811796 |

So trial 1 of job `j31`, on an unchanged build as arm `a`, scores 1499.877250.

### 5.2 Determinism

- The seed interface is: `seed` in `noise.toml`, plus the job id and the trial index that the core passes in the environment (`HX_JOB_ID`, `HX_TRIAL_INDEX`). There is no other source of chance.
- A job resubmitted under the same id gives the same trials. A new job, which has a new id, gives fresh ones.
- Every test prints the seed it used.

### 5.3 Time

By default time is **virtual**: set-up and the wait for the start age are added up, not slept, and `process_age_s` reports the virtual age. A trial then takes milliseconds. With `time = "real"` the pack sleeps for the times it reports; the crash tests use it, and one test of each kind should.

The core compares `process_age_s` with its own clock, which virtual time would fail. The pack therefore sets `protocol.clock = "virtual"` ([03](../../docs/spec/03-pack-interface.md#23-field-by-field)); a copy of the pack for real time sets `real`. The core reads the field and never the pack's name.

### 5.4 The device

`run --device` reads the file named by `device_file` in `noise.toml`. Absent, the device is free at 40 degrees. A test writes it to simulate another user or heat:

```json
{"v":1,"state":"busy","temp_c":47,"processes":[{"what":"mock unknown process","ours":false}]}
```

## 6. The knobs and the named builds

`tree/solver/toy.toml`, the unchanged build:

```toml
lineage = "main"           # main | alt
base_gain = 0.0            # units, always on
setup_s = 1.0              # set-up before timing
wrong_output = -1          # index of one output to corrupt; -1: none
wrong_all = false          # a ceiling arm: every output is wrong
fail_build = false
build_seconds = 0.0        # real seconds, to have something to interrupt
run_seconds = 0.0
crash_at_trial = -1        # exit by signal at this trial index

# One table per piece, each behind its own switch:
# [[piece]]
# switch = "P1"
# gain = 0.3               # true local gain
# official_gain = 0.3      # true gain on the official side; default: the same
# fallback = false         # true: silently take the base path, gain nothing
# blind = false
# [[interaction]]
# switches = ["P1", "P2"]
# gain = -0.2              # added when both are on
```

The artifact's true gain is `base_gain`, plus each piece that is on and does not fall back, plus the interactions of the pieces that are on.

| Variant | Changed knob | Expected behaviour of the core | Test |
|---|---|---|---|
| `gain-0` | a piece of 0 | accepted no more often than the simulation says | M0-T03 |
| `gain-0.3`, `gain-0.6`, `gain-1.2` | a piece of that size | accepted at the simulated rate, within 5 points | M0-T03 |
| `slow-1` | `base_gain = -1.0` | `worse` | M0-T04, on the toy |
| `late-2` | `setup_s = 3.0` | two extra seconds, still inside the start age: all ages equal, a worthless candidate | M0-T02 |
| `late-10` | `setup_s = 11.0` | set-up passes the start age: true age reported, job `void` with `unequal_process_age` | M0-T02 |
| `wrong-first`, `wrong-middle`, `wrong-last` | `wrong_output` = 0, 511, 1023 | `refused`, exactness; no trial exists | M0-T05 |
| `ceiling-3` | `wrong_all`, `base_gain = 3.1` | timed only as `ceiling`; its commit is never a candidate again | M0-T05 |
| `no-build` | `fail_build` | `refused`, build | M0-05 |
| `outside` | a file outside `solver/` | `refused`, path, before queueing | M0-T06 |
| `slow-steps` | `build_seconds`, `run_seconds` | something to kill | M0-T07 |
| `fallback` | a piece with `fallback = true` | trials report path `base`, expected `fast`: job `void` with `fallback_path` | bench |
| `crash` | `crash_at_trial = 7` | job `void` with `missing_trial` | bench |
| `rider` | `gain = 0`, `official_gain = 0.4`, `blind = true` | `rider`, no credit in the chance to pass | judge |
| `stack-4` | four pieces of 0.3 | singly slow to confirm, together at the first look | M2-10 |
| `cancel` | two pieces of 0.6 with an interaction of -1.2 | the stack reads under half the sum; taking one out finds the pair | M2-10 |

`late-2` tests the guard only if the trap bites without it. The conformance test therefore also runs both arms with the wait for the start age removed, and requires a difference of about +1.8.

`path` is `fast` when at least one piece is on and none falls back, otherwise `base`.

## 7. How many trials, and how fast

M0-T03 sends 4,000 candidates through the judge. At two to about four and a half jobs each and 13 processes a job, that is of the order of 170,000 trials [C]. Starting a process for each may take too long.

PROPOSED:

- the score of section 5.1 is also available to the test program as a function, and M0-T03 computes its trials in-process, in the same job shape and order;
- 20 of the 4,000 candidates are also run through the real queue with real processes, and must give identical trials.

**What to expect.** Our simulation of the verdict rule on this noise model, 20,000 candidates per cell, control pooled from base and copy [C]:

| True gain | `arm_sd` 0.085 (0.25 per job): accepted, mean jobs | `arm_sd` 0.202 (0.36 per job): accepted, mean jobs |
|---|---|---|
| 0 | 2 %, 4.4 | 3 %, 4.4 |
| 0.3 | 94 %, 4.4 | 67 %, 5.6 |
| 0.6 | over 99 %, 2.1 | over 99 %, 2.9 |
| 1.2 | over 99 %, 2.0 | over 99 %, 2.0 |

The planning table of the founding issue has 5 % at a gain of 0. The difference is not an error of the toy. The error bar is that of copy-minus-base, while the judged difference uses a control pooled from two arms and is quieter, so the rule is slightly conservative ([EVIDENCE.md](../../docs/EVIDENCE.md), section 3). **The judge's own simulation must pool the control as the judge does.** One that draws candidate-minus-control directly at 0.25 predicts 5 % and hides this. M0-T03 compares with the judge's simulation, not with this table.

## 8. The mock official side

`official` answers from `public/list.json` and a state directory outside the pack, named by `official_state` in `noise.toml`.

| Call | Behaviour |
|---|---|
| `read` | bar, step, runs in flight and the items of the list, with trees |
| `submit` | adds an item with a new id, draws its score when `wait` or `read` is next called after its delay |
| `wait` | the item's state and score |

```
official score = 1500 + official gain of the build
               + 0.55 x Z("toy|<seed>|official|<item id>")
               - 4.5 if the bad-draw key falls in the lowest tenth
```

The bad-draw key is `toy|<seed>|bad|<item id>`: read the first 8 bytes of its SHA-256 as an integer and divide by 2^64. Below 0.1 the run reads low. The spread and the share follow the field record.

**Lineages, for the panel (M0-T11).** The local offset is 0.0 for `main` and 2.5 for `alt`. `public/` holds five trees with several scores each: two of `main`, two of `alt`, and one more of `main`, so that leaving one out is possible later (M3-T01). A sixth tree belongs to a lineage `new` with no scores, which `hx chance` must refuse. A correct panel recovers 0.0 and 2.5 within its stated error.

**Switches for M3**, set in the state directory by a test: accept and drop the reply, refuse with `rate_limit`, delay, change the bar, change the step. The mock counts every call it receives.

M0 needs `read` only. `submit`, `wait` and the switches come with M3-05.

## 9. Which M0 test uses what

| Test | On the toy | Also needs the real card |
|---|---|---|
| M0-T01 Null | unchanged build as candidate: checks the test's own machinery | yes: it passes only with real jobs |
| M0-T02 Start-up trap | `late-2`, `late-10` | yes, once |
| M0-T03 Planted gains | the four gains, 1,000 each | no |
| M0-T04 Sensitivity | `slow-1`: checks the machinery | yes: it passes only on the real card |
| M0-T05 Exactness | the three `wrong-*`, `ceiling-3` | no |
| M0-T06 Pinning | any build, `outside` | no |
| M0-T07 Crash | `slow-steps` with real time | no |
| M0-T08 Rebuild | the ledger of T03 and T07 | no |
| M0-T09 Foreign process | the device file | no |
| M0-T10 Backtest | generated trials in [fixtures](../../fixtures/README.md) | needs stored real trials, not the card |
| M0-T11 Panel | the trees of section 8: checks the machinery | yes |

So every M0 test can run its code without a GPU, and M0-T01, T02, T04, T10 and T11 are passed only with real data. A toy run of those is reported as what it is, never as the pass.

## 10. Tests of the pack itself

1. The four test values of section 5.1, the score, and the three outputs of section 4 are reproduced.
2. The same job id twice gives identical trials; another job id does not.
3. Over 10,000 generated jobs, copy-minus-base has a mean near 0 and a standard deviation of 0.25 within 0.01.
4. Each variant changes what its row says, and nothing else.
5. A switched-off piece gives the base's artifact hash.
6. `hx test pack packs/toy` passes ([03-pack-interface.md](../../docs/spec/03-pack-interface.md#9-conformance-of-a-pack)).
