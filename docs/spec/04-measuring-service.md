# 04. The measuring service

This file specifies the bench and its judge: how a commit becomes a pinned binary, a queued job, a set of raw trials and a verdict, and how the card's readings are tied to the official machine. It elaborates section 8 of the [founding issue](../FOUNDING_ISSUE.md) (decisions D20 to D25) in full, the measuring steps of its section 7 (D12, D14), and the chance to pass of its section 11, with the statistics of section 3 and the interfaces of section 11 of the [evidence appendix](../EVIDENCE.md). Records, events and message shapes are in [02-data-model.md](02-data-model.md); the pack's constants and executables are in [03-pack-interface.md](03-pack-interface.md); the release rule that uses the chance is in [08-privacy-and-release.md](08-privacy-and-release.md).

Numbers marked [C] are calculations or simulations with normal noise. They are planning figures: the service replaces them with its own from M0. Where a figure comes from a simulation of the verdict rule, this file says "simulated, to be reproduced by M0-T03": the judge ships with its own simulation, and M0-T03 checks that simulation against planted gains. A unit is one point of the pack's score.

Amended by D45 (any-goal judges). Sections 1 to 16 describe the judge of kind `program`: "the judge" in them is the verdict rule together with the job protocol of D20 to D22. The verdict rule itself is one for every kind, and its words are fixed. [Section 17](#17-judges-of-several-kinds) says what a kind may change and what it may not; the kinds are specified in [11-goals-and-judges.md](11-goals-and-judges.md).

## 1. The service at a glance

The bench is the only route to the evaluator and the only writer of `measured` (D8). It is a plain program; no agent can edit it, its plan or a verdict.

| Word | Meaning here |
|---|---|
| arm | one build timed in a job: `base`, `copy`, and one of `candidate`, `ceiling`, `trace`, `panel` |
| trial | one timed run of one arm, in a fresh process |
| round | one pass over the three arms |
| job | one visit to the card: a lead-in run and the pack's number of rounds. **The unit of evidence** |
| series | all jobs of one build against one base, on one evaluator, under one protocol version ([02](02-data-model.md#34-the-series)). A verdict belongs to a series |
| look | a moment fixed in advance at which the judge may decide: after 2, 4 and 8 jobs of a series |
| plan | the numbers the judge uses for a series, stored with every verdict |
| null history | one copy-minus-base value per job, kept per evaluator and protocol version |

| Interface | Used by | Effect |
|---|---|---|
| `./ask check`, `./ask measure`, `./ask runs` | a leg, through the file drop | shapes in [02](02-data-model.md#8-the-file-drop) |
| `hx measure` | the owner, from any terminal (from M0) | the same request, for a commit, belonging to no question; command line in [09-owner-controls.md](09-owner-controls.md) |
| `hx chance <tree>` | the owner (from M0), the release program | section 13 |
| `judge(trials, plan) -> verdict` | the bench only | section 8 |
| `hx-eval` | the bench, on the evaluator host | [01-architecture.md](01-architecture.md#43-the-evaluator-side-agent) |

## 2. From a request to a pinned binary

Legs and the owner submit **a commit, never a path** and never a binary. For each request the bench does the following, all of it outside the lock.

| Step | What happens | If it fails |
|---|---|---|
| 1. Paths | every path the commit changes against its base is in the pack's editable list | job created as `refused`, reason `path`; nothing is queued (M0-T06) |
| 2. Mark | the commit and its binary are not marked non-exact for ever (section 10) | request refused, reason `marked_ceiling` (M0-T05) |
| 3. Clean build | a fresh checkout of the commit in an empty tree, the pack's `build` with release flags, on a machine that meets the pack's `needs` for the build | job `refused`, reason `build` |
| 4. Hash | the whole build output is hashed ([02](02-data-model.md#2-common-conventions), artifact hash), not the first part of a file | |
| 5. Own copy | the bench stores its own copy in the blob store and sends it to the evaluator by hash; the evaluator verifies the hash before it stores the copy read-only | the evaluator refuses a mismatch |
| 6. Correctness | section 3 | job `refused`, reason `exactness` |
| 7. Series | a series is opened and its first jobs are queued (section 4) | |

Rules:

- **The pinned copy is what runs.** Deleting the clone, changing the source or replacing the built file after submission changes nothing (M0-T06). The evaluator never builds.
- The base is built the same way, from the base commit. The **copy** is the same bytes stored under another name: PROPOSED: another directory and file name on the evaluator, so that nothing keyed on a path is shared between base and copy.
- A build is never taken from a leg's clone, an agent's build directory or a cache that an agent can write.
- PROPOSED: if a later clean build of the same commit gives another hash, it is a new artifact. A series never mixes two artifacts; the bench records the difference and alerts, since it means the pack's build is not reproducible.
- Builds and checks run in parallel with a timed run. Only the timed run holds the lock (section 5).

## 3. The correctness gate

No timing of a candidate happens before the gate has passed.

| Check | Applies to | Passes when |
|---|---|---|
| exactness | every `candidate`, every stack, every release input | the pack's `check` says the full output is exact |
| switch off equals base | a candidate behind a switch | the build with its switch off (`build --off`) equals the base, as the pack's `check --equals` says |
| forced on | a candidate that has a fallback path | one run with the piece's path forced on (`check --force`) is exact, and that path was really taken |

- A build wrong in one output, the last one included, ends as `refused` with reason `exactness`. No `trial` row exists for it (M0-T05).
- For kinds `ceiling` and `trace` the check is run and recorded, and does not gate: a ceiling arm is wrong on purpose (section 10).
- The pack says what `check` needs: `none`, `toolchain`, `any_gpu` or `evaluator`. A check that needs `evaluator` is a short job in the same queue and holds the lock while it runs. PROPOSED: it queues at the level of the measurement it gates, and at level 5 for a bare `./ask check`.
- **A different GPU model may prove exactness. It may never price.**
- Whether "equals the base" means identical bytes or identical behaviour is the pack's choice, open in [03](03-pack-interface.md#52-check).

**Cheap proxies (D24).** Simulators, counters and other GPU models may find questions and prove exactness. They never price a small gain, never enter a verdict, and never stand in for a job. A counter that does not move as a leg predicted never blocks a measurement: the verdict is stored with `mechanism_unknown`, and nobody builds on the explanation until a log confirms it.

## 4. The queue

One table and one lock file. A queue daemon adds nothing, because interleaving must be ours.

### 4.1 Priorities

Highest first. The level is stored on the job as `priority`, 1 to 6.

| Level | Work |
|---|---|
| 1 | the instrument's own checks (null races ordered by a freeze, by M0 or by the owner); calibration after a change of lineage; release confirmation |
| 2 | later looks of a candidate in progress (its jobs 3 to 8); stack confirmation |
| 3 | lifts |
| 4 | ceiling arms and traces. A trace never enters a verdict |
| 5 | first looks (jobs 1 and 2 of a new candidate) |
| 6 | when idle: null races, panel refresh, a daily race of the whole stack against the last independently confirmed one |

- **A waiting job gains one level per hour.** PROPOSED: effective level = `max(1, level - whole hours waited)`; among equal effective levels, the job created first runs first.
- PROPOSED: level 6 work is created only when nothing else is queued, so it never waits and never ages.
- PROPOSED: take-out runs (section 11) queue at level 2, with the stack they belong to.
- Lifts stand before ceiling arms because a lift loses value by the minute and a ceiling does not.
- PROPOSED: a job that returns to `ready` after a crash or a stop keeps its creation time, and so its place.

### 4.2 The allowance

Each leg has an allowance: **three jobs of its own asking before a verdict, one queued at a time** [O]. The later looks of D22 are scheduled by the service and do not count. Why: in one public dataset one model asked for about 1 evaluation per worker-hour and another for 16, so one eager leg can fill the queue alone.

The question's `card_allowance` holds the number. The founding issue does not say how the two jobs of a first look are counted.

PROPOSED:

- One accepted `measure` request counts as one, whatever its kind and however many jobs the service schedules for it: the second job of a first look, the repeat of a ceiling arm, a replacement for a void job and all later looks are scheduled by the service.
- A request refused before queueing (`path`, `build`, `exactness`) counts as nothing. `check` and `runs` never count.
- "One queued at a time" means: a leg has at most one request whose first answer with an outcome has not arrived. A second one is refused with `one_at_a_time`; one over the allowance with `allowance`.
- An unchanged commit is not measured twice. A leg that sends `measure` for an artifact that already has a series against the same base gets that series' answer. A new series for the same artifact is opened only by the service (section 8.9), inside a stack, or by the owner. Without this rule a leg could repeat a `stopped` candidate until it passed.

`hx measure` from the owner's terminal has no allowance.

## 5. The lock and the foreign-process rule

- **One lock per evaluator. Only the timed run holds it:** it is taken immediately before the first process of a job (the lead-in run) and released immediately after the last. Why: with builds inside the lock, one team's GPUs were 13 % busy.
- **Unknown processes on the device count as busy: wait, record, never compete, never kill.** The job record keeps the wait and what was seen (`wait_s`, `foreign`). No trial starts while a foreign process is present, and the process is never signalled (M0-T09). The owner is alerted after 60 minutes.
- A foreign process that appears **during** a job is a recorded fault: the job is `void` (section 6.4).
- Where a batch scheduler already guards the card, **it is the lock**: the service submits one job at a time and cancels only its own.
- How the device is probed is the pack's business: the evaluator-side agent calls the pack's `run --device` before it takes the lock and before each trial ([03](03-pack-interface.md#53-run)), and answers free, ours, or held by a foreign process.

**Evaluators (D25).** Every job carries an `evaluator_id`. Null history, error bar, freeze state and offsets are kept per evaluator; a series never mixes two. The owner decides in advance whether a rented card of the same model may be used, with a spending limit; the default is no. When the main card is taken, the service alerts at once and offers the pre-approved card, which must have been calibrated by the same panel beforehand. Otherwise it freezes releases that need a new measurement and the runner moves legs to stored trials.

## 6. The protocol of one job (D20)

### 6.1 Arms

| Arm | What it is |
|---|---|
| `base` | the pinned build of the series' base |
| `copy` | a byte-identical copy of the base under another name. Present in every job |
| third arm | one `candidate`, or one `ceiling`, `trace` or `panel` build. Never more: six arms in one job tripled the error [F] |

The pack's `run` sees only a neutral arm name, never the role. A null job (base against copy) keeps this shape: PROPOSED: its third arm is a second byte-identical copy.

### 6.2 Order

An uncounted **lead-in run**, which is the warm-up, then the pack's number of rounds in **palindromic order**: the arms in one order, then in reverse, so that slow drift cancels. With four rounds:

```
lead-in   round 1   round 2   round 3   round 4
   a      a b c     c b a     a b c     c b a
```

PROPOSED: `a` is the base, `b` the copy, `c` the third arm; the lead-in runs the base; the number of rounds is even. The order actually run is stored on the job. Every arm then has the same mean position in the job.

### 6.3 Every trial

1. The start temperature is gated: the trial does not start until the device is at or below `protocol.start_temp_max_c`. If it does not get there within `protocol.gate_timeout_s`, the job is void. A pack without that field has no gate.
2. A **fresh process** is started for the trial, on the pinned binary. Full length, release build. Half-length runs had a spread of 0.90 against 0.31 [F].
3. **The process has the same age when timing starts, whatever its set-up took.** The pack's `run` holds the start until the process is `protocol.start_age_s` old; the trial reports its age at the start of timing and its set-up time. Why: the same binary started two seconds later read about 1.8 units higher [F].
4. The run prints one JSON trial: raw score, process age at start, set-up time, code path taken, counters by phase; the service adds the clock, power and temperature series.
5. **The mean is recorded, never the best run.**

Rounds per job, lead-in, start age and its tolerance, gate temperature and its wait are **pack constants**: the `[protocol]` table of `pack.toml` ([03](03-pack-interface.md#22-the-full-form)). They belong to the protocol version (section 12). The palindromic order, the three arms and the looks are the core's rules and are the same for every pack. The toy pack has no device: its gate and its process-age effect are synthetic, so that every rule here can be tested without a GPU.

### 6.4 Faults that void a job (D21)

A job is void **only** for a recorded fault. The copy reading oddly is never one.

| Fault (`reason`) | Recorded when |
|---|---|
| `foreign_process` | an unknown process was on the device during the timed run |
| `temperature_gate` | the gate was not met within the pack's wait |
| `fallback_path` | a trial reports a code path other than the `expected_path` of its build. A candidate reports the path it took; a silent fallback voids the job |
| `missing_trial` | a planned trial has no result: crash, timeout, unreadable output, or a candidate's timed output was wrong although its build had passed `check` (with an alert) |
| `unequal_process_age` | the ages at the start of timing differ between trials of the job by more than `protocol.age_tolerance_s`, or a reported age is impossible by the core's own clock (M0-T02) |

- All trials of a void job are kept and can be queried (D10). None enters a verdict, and the job gives no value to the null history.
- The service queues a replacement job in the same series, at the same level. PROPOSED: after two void jobs in a row in one series, it stops replacing and alerts.
- Voiding every job whose copy differs from the base by more than one standard error would discard 32 % of honest jobs, and 56 % with a hidden per-job error of 0.3 [C]. That is why the copy sets the error bar and never voids.

### 6.5 Raw trials are kept (D10)

- Every trial of every job is stored as it came, with its telemetry: counted and lead-in, of `done`, void and interrupted jobs, of candidates, ceilings, traces and panels.
- A stored trial is never edited or deleted. A verdict is computed from trials and can be computed again.
- Trials can be queried without the card, with `./ask runs`, filtered by class ([02](02-data-model.md#84-runs)). Why: the lead for one of our best late pieces sat in 44 stored trials [F].

## 7. Job states and crash recovery

`queued > building > checking > ready > running > done`, or `refused` (reason `build`, `exactness` or `path`), or `void` (a fault of section 6.4). **Only `running` holds the card.** The transition table is in [02](02-data-model.md#101-job).

Every job has an id assigned by the ledger before anything is sent to the evaluator, and the evaluator-side agent keys everything on it. A job survives the loss of the connection and of the supervisor.

**On restart, each unfinished job is looked up by id on its evaluator:**

| Found on the evaluator | Action |
|---|---|
| running, or waiting for the device | adopt it: go on waiting for it |
| finished | collect it: fetch all trials, then mark it `done` |
| absent | resubmit it from the pinned binary, once; only in this case |
| failed part-way | PROPOSED: collect what exists; the job is `void` with `missing_trial`; a replacement is queued |

- **No partial trial enters a verdict.** Trials of an interrupted run are stored with `interrupted`; only trials of a job in state `done` reach the judge.
- Each job id has exactly one complete run (M0-T07). Starting a known id again returns its present state and starts nothing.
- A job killed in `building` or `checking` goes back to `queued`, and the step is repeated from the commit. Its half-written directory is deleted.
- A kill between the append of an event and the update of the view is repaired by the ledger ([02](02-data-model.md#4-append-update-rebuild)).
- If the evaluator cannot be reached, the queue is held and nothing is resubmitted until the job has been looked up.

## 8. The judge

### 8.1 Contract

`judge(trials, plan) -> verdict` is a **pure function**: no clock, no random number, no file, no network, no state between calls. The same input gives the same verdict, in any order of calls (M0-T08 depends on it).

| Input | Content |
|---|---|
| `trials` | the counted trials of the series' jobs in state `done`, in job order. Lead-in trials and trials of void, refused or interrupted jobs are not passed in |
| `plan` | `looks`, `accept_se`, `worse_se`, `job_error`, `job_error_source`, `null_jobs`, `spread_provisional`, `smallest_gain`, `blind_spot` ([02](02-data-model.md#33-the-plan-of-a-verdict)) |

| Output | Content |
|---|---|
| `outcome` | `continue`, or a verdict: `accepted`, `worse`, `stopped`, `level`, `unresolved`, `rider` |
| `mean`, `se`, `jobs` | the numbers below and the job ids used |

**The plan is fixed in advance.** `looks`, the two thresholds, `smallest_gain` and `blind_spot` are set when the series opens and never change afterwards. `job_error` is the only part that moves: the bench reads it from the null history when a look is due and stores the value used with that look. The judge never estimates it from the series it is judging.

The bench calls the judge only when the number of `done` jobs in the series equals a look. Between looks nothing is decided and no mean is reported: looking after every run accepted 11.4 % of identical candidates in one replay [M].

### 8.2 One value per job

For job `j` of a series, with the counted trials only:

```
d_j = mean(score of the third arm) - mean(score of base and copy together)
c_j = mean(score of copy) - mean(score of base)
```

- The base and its copy are **pooled as the control**, so the null arm is not wasted.
- `d_j` feeds the verdict. `c_j` feeds the null history.
- Rounds inside one job may share an error. That is why the job is the unit: a rule with looks after 4, 8 and 13 rounds, under a per-job error of 0.3, accepts about 20 % of worthless candidates, 12 % of them at a first look that is a single job [C] (simulated, to be reproduced by M0-T03).

### 8.3 The error bar comes from the null history (D21)

```
job_error = standard deviation of c_j over the null history
se(n)     = job_error / sqrt(n)        for a look after n jobs
```

The null history holds one `c_j` for every `done` job with a base and a copy arm, on this evaluator, under this protocol version: candidates, ceilings, panels and null races alike. It is never the spread inside one job. Our printed errors, taken inside jobs, were 0.04 to 0.20 where seven byte-identical copies, one job each, gave 0.23 [F].

| Null values available | `job_error_source` | `job_error` | Printed with every verdict |
|---|---|---|---|
| fewer than 10 | `planned` | the pack's `verdict.planned_job_error`: 0.25 units for the first pack | `spread provisional` |
| 10 to 19 | `history` | from the history | `spread provisional` |
| 20 or more | `history` | from the history | |

- PROPOSED: the sample standard deviation (divisor `n - 1`) about the history's own mean, over the whole history of the protocol version. A drifting mean is caught by the freeze (section 8.10), not hidden in the spread. OPEN: whether to use a sliding window once the history is long.
- The service uses the spread of copy-minus-base as the standard error of one job's candidate-minus-control. That is slightly conservative, because the control pools two arms: with independent arms the true figure is `sqrt(1.5 / 2) = 0.87` of it [C].
- The spread itself is uncertain: by about 29 % (one standard error) from seven null jobs, 24 % from ten, 16 % from twenty [C].
- **The planning value** rounds up the 0.23 above. If the service assumed 0.25 and the truth were 0.36, false accepts would rise from 5 % to about 15 % [C] (simulated, to be reproduced by M0-T03). M0-T01 therefore measures the spread on at least ten real null jobs before any verdict counts, and every later job keeps measuring it.

**What M0 prints (E0).** The per-round spread (standard deviation of copy-minus-base within one round, planning value 0.43) beside the per-job spread (planning value 0.25). They answer open question 7, whether a hidden error per job exists:

```
expected per-job spread without a hidden error = per-round spread / sqrt(rounds per job)
                                               = 0.43 / sqrt(4) = 0.215
hidden per-job error = sqrt(per-job spread^2 - expected^2)
                     = sqrt(0.23^2 - 0.215^2) = about 0.08      (field figures; seven jobs cannot tell this from zero)
```

### 8.4 The rule at a look (D22)

After `n` jobs, with `n` in `looks`:

```
mean = (d_1 + ... + d_n) / n
se   = job_error / sqrt(n)
```

| Order | Condition | Outcome |
|---|---|---|
| 1 | `mean >= accept_se * se` (2.0) | `accepted` |
| 2 | `mean <= -worse_se * se` (2.0) | `worse` |
| 3 | `n` is 2 or 4, and `mean <= 0` | `stopped` |
| 4 | `n` is 2 or 4 | `continue`: the service schedules the jobs up to the next look |
| 5 | `n` is 8, and the interval lies wholly below `smallest_gain` | `level` |
| 6 | `n` is 8 | `unresolved` |

Then, if `blind_spot` is set and the outcome is `stopped`, `level` or `unresolved`, the outcome becomes `rider` (section 8.6).

- PROPOSED: "the interval excludes the pack's smallest useful gain" means `mean + 2.0 * se < smallest_gain`, with the same 2.0 as the accept threshold.
- PROPOSED (from [M0](../milestones/M0.md)): with a `job_error` of exactly zero, on a deterministic pack, `accepted` also needs `mean > 0`.
- While acceptances are frozen (section 8.10) no look is computed.

### 8.5 The outcomes

| Outcome | When | What it says |
|---|---|---|
| `continue` | looks 1 and 2 | not decided; not a verdict. The mean and error go to the asking leg only |
| `accepted` | any look | the gain is real at the plan's error rate |
| `worse` | any look | a loss |
| `stopped` | looks 1 and 2 | at or below zero early. **It frees the card and closes nothing** |
| `level` | look 3 | no useful gain: the interval excludes the pack's smallest useful gain |
| `unresolved` | look 3 | eight jobs could not tell |
| `rider` | any look | section 8.6 |

Why `stopped` closes nothing: a real gain of 0.3 is stopped at an early look in about 5 % of cases at a per-job error of 0.25, and 13 % at 0.36 [C] (simulated, to be reproduced by M0-T03).

### 8.6 Riders

A `rider` is a piece that is exact, not `worse`, and acts on a listed blind spot of this instrument. The pack lists the blind spots. A rider earns no credit in the chance to pass, and it is carried in the next release if the stack loses nothing with it (section 11).

- PROPOSED: the request names the blind spot (`blind_spot`, an id from the pack's `[[blind_spot]]` list); the bench refuses an id that is not in the list (reason `blind_spot`) and otherwise stores it in the plan before the first job.
- OPEN: D22 says "not `worse`"; section 18 of the founding issue says "a level reading". This file follows D22, so `stopped` and `unresolved` on a listed blind spot also give `rider`. Narrow it to `level` if riders turn out to be claimed too freely.
- A rider supports no closure and no price.

### 8.7 Worked examples

With `job_error = 0.25`, the planning value:

| Look | Jobs | `se` | `accepted` from | `worse` from |
|---|---|---|---|---|
| 1 | 2 | 0.25 / sqrt(2) = 0.177 | +0.354 | -0.354 |
| 2 | 4 | 0.125 | +0.250 | -0.250 |
| 3 | 8 | 0.088 | +0.177 | -0.177 |

1. **The sample reply of the file drop.** Two jobs give `d = 0.42, 0.18`. `mean = 0.30`, `se = 0.18`, ratio 1.7: below 2.0 and above zero, so `continue`. This is the reply `{"outcome":"continue","mean":0.30,"se":0.18,"jobs_used":2}` of EVIDENCE.md, section 11.2.
2. **Accepted at the second look.** Jobs 3 and 4 give `0.36, 0.28`. `mean = 0.31`, `se = 0.125`, ratio 2.5: `accepted` after 4 jobs.
3. **Stopped.** Two jobs give `0.10, -0.16`. `mean = -0.03`: at or below zero at an early look, and above -0.354, so `stopped`. No closure may cite it.
4. **Level and unresolved**, with `smallest_gain = 0.3`. After 8 jobs the half-width is `2.0 * 0.088 = 0.177`. A mean of +0.05 gives an upper end of 0.227, below 0.3: `level`. A mean of +0.15 gives 0.327: `unresolved`.
5. **A slowed build** (M0-T04). A true loss of 1 unit lies `1 / 0.177 = 5.7` standard errors below zero at the first look: `worse` after 2 jobs.
6. **A stack of four real gains of 0.3** (D14) is 1.2 units: `1.2 / 0.177 = 6.8` standard errors at the first look. It confirms in 2 jobs, where one such piece alone takes four to five.
7. **With the pessimistic 0.36**, the three accept thresholds are +0.509, +0.360 and +0.255.

### 8.8 The planning table

Looks after 2, 4 and 8 jobs; accept at 2.0 standard errors; stop at or below zero. 400,000 simulated candidates per cell [C]. **Simulated, to be reproduced by M0-T03**, which runs 1,000 planted candidates each at 0, 0.3, 0.6 and 1.2 on the toy pack and requires the accepted share to be within 5 points of the judge's own simulation.

| True gain | Per-job error 0.25 (planning value): accepted, mean jobs | Per-job error 0.36 (pessimistic): accepted, mean jobs |
|---|---|---|
| 0 | 5 %, 4.3 | 5 %, 4.3 |
| 0.3 | 90 %, 4.2 | 66 %, 5.1 |
| 0.6 | over 99 %, 2.2 | 99 %, 3.0 |

- A gain of 1.2 is accepted at the first look in every simulated case, in 2.0 jobs (simulated, to be reproduced by M0-T03).
- Three independent simulations with a per-job error near 0.3 put the detection of a 0.3 gain at 66 %, 73 % and 79 %. Treat the table as an order of size.
- A verdict costs four to five jobs on average, so one card at about eight jobs an hour yields fewer than two verdicts an hour.
- M0 deliverable: the judge's simulation prints this table for the measured spread, and that table replaces this one.

### 8.9 Selection is not evidence

The best of 15 worthless candidates shows about +0.4 after one job, by luck alone [C]: the largest of 15 normal draws averages 1.74 standard deviations, and `1.74 * 0.25 = 0.43`. So:

- a candidate picked as the best of several is **measured again on fresh jobs**, in a new series. The jobs that selected it are not counted;
- the mean of a job is never the best run of that job;
- a one-job number never travels: it is not reported to the leg and enters no brief.

### 8.10 The freeze (D21)

Acceptances freeze, with an alert, when the last ten values of the null history:

```
(a) average more than two standard errors from zero:   |mean(c)| > 2 * job_error / sqrt(10)
(b) or spread more than 1.5 times the planned value:   sd(c)    > 1.5 * job_error
```

With `job_error = 0.25`: (a) the mean of the last ten copies is beyond ±0.158; (b) their spread is above 0.375.

- PROPOSED: "two standard errors" is the standard error of the mean of ten, and "the planned value" is the `job_error` in force.
- PROPOSED: while frozen, no look is computed for any series on that evaluator, and no stack becomes a base. Running jobs finish and their trials are kept. The queue runs null races at level 1. The founding issue requires the freeze only for acceptances; holding every outcome is the simpler rule, and a biased instrument makes `worse` and `level` suspect too.
- PROPOSED: the freeze lifts when the last ten values pass both tests again, or when the owner lifts it with a recorded reason. Looks that were due are then computed.
- On a sound instrument, ten independent values trip (a) in about 5 % of cases and (b) in about 2 %; if the true spread is 0.36 against a planned 0.25, (b) trips in about 37 % [C, computed for this file]. The freeze is an alarm, not a test of the instrument: M0-T01 is the test.
- Every change of state is recorded with the null mean, its standard error and the null spread.

## 9. What a verdict may and may not create

| Outcome | Ends the series | A closure | A price | A stack entry | Credit in the chance to pass |
|---|---|---|---|---|---|
| `continue` | no | no | no | no | no |
| `accepted` | yes | no | no | yes: a piece, state `provisional`, with its value, error and base | only after its stack is confirmed |
| `unresolved`, mean above zero | yes | no | no | PROPOSED: yes, `provisional`: this is the "positive but unproven piece" of section 7 of the founding issue | only after its stack is confirmed |
| `unresolved`, mean at or below zero | yes | no | no | no | no |
| `stopped` | yes | **no** | no | no | no |
| `level` | yes | may support one | no | no | no |
| `worse` | yes | may support one | no | no | no |
| `rider` | yes | no | no | yes: a piece, state `rider` | none |
| `priced` (a ceiling, section 10) | yes | not by itself | yes | **never** | no |
| `traced` (a trace) | yes | no | no | never | no |

- **Only `level` and `worse` can support a closure.** "Did not build", `stopped` and `unresolved` close nothing (D9). The closure itself is written by the runner with the verdict's id; its required fields are in [05-work-lifecycle.md](05-work-lifecycle.md).
- A closure covers the exact form and base of the series, never the idea.
- A verdict is never edited. A later measurement is a new series and a new verdict.
- **A `price` claim comes only from a ceiling.** For a patch that takes minutes, the patch is its own price (D12): the question cites the candidate's verdict, and no `price` claim is written.
- OPEN: whether a piece still at `continue` after its first look may join the provisional stack, to save its later looks. D14 points that way ("confirm stacks, not every small piece"); the founding issue does not say when a piece joins.
- Whether a verdict closes the leg's question is decided in [05](05-work-lifecycle.md), not here.

## 10. Ceiling and trace jobs

### 10.1 Ceiling

A ceiling arm prices a pool before a long build (D12). It is a build that is wrong on purpose: it **removes** a cost, with wrong output; or it is an exact arm that **adds** a known cost.

- Request: `measure` with kind `ceiling`; `removes` is required and names the resource.
- Shape: base, copy, ceiling arm. **Two jobs**: the arm is repeated in a second job, because a thermal step once faked a ceiling [F].
- Removed data must be refilled with random bytes, because zeroed data once faked a ceiling [F]. The bench cannot see this; the brief tells the builder.
- Answer: `priced`. The bench writes a `price` claim of origin `measured`: the resource removed, `value = (d_1 + d_2) / 2`, `se = job_error / sqrt(2)`, `jobs = 2`, the base, and the scope "removing this resource, by this arm, on this base".
- PROPOSED: if the two jobs differ by more than `2 * sqrt(2) * job_error`, the price is stored with a flag and is not used to rank until the arm has been run again.
- For an arm that adds a cost, the value is the measured difference with its sign, and the statement says what was added.

**What a ceiling may close.** A ceiling bounds only the resource its arm removed. A low reading lowers the question's priority and can close "removing this resource, by this arm, on this base", **never the idea**. Why: one ceiling read +0.08 (standard error 0.20), the idea was closed, and a rival's exact form read +0.5 on the same card [F].

OPEN: D12 lets a low ceiling close that narrow statement, and D22 lets only `level` and `worse` support a closure. After two jobs a low reading is neither. PROPOSED: after its two jobs a ceiling gives a price and no closure. The narrow closure is written only when the same arm, continued to eight jobs under the normal plan at the owner's or the scheduler's request, ends `level` or `worse`.

**Why a ceiling build can never enter a stack or a release.** It is wrong, or slow, by design. In a stack it would turn every later reading into a reading of a wrong program; in a release it would publish one. So kind `ceiling` marks the build **non-exact for ever**:

- the mark is set when the artifact is built, on the commit and on the artifact hash, and is never removed ([02](02-data-model.md#7-the-sqlite-view), `never_exact`);
- every later request to use that commit or that binary as a candidate, a stack member or a release input is refused, whatever its `check` says (M0-T05);
- the exactness gate stands behind the mark: a wrong-output tree that returns under a new commit still fails `check`.

### 10.2 Trace

A trace is an instrumented run, used to learn where time, bytes or watts go.

- Request: `measure` with kind `trace`. Level 4. Answer: `traced`, with the trial ids to read with `./ask runs`.
- **A trace never enters a verdict**, a price or the null history, because instrumented builds changed the code they measured [F].
- A trace uses the pack's counter run (`run --counters`), which may be instrumented. PROPOSED: a trace job runs the trace arm only, without base and copy.
- A claim that rests on a trace is written by a leg with origin `derived`, citing the trial ids.

## 11. Stacks (D14)

Confirm stacks, not every small piece.

- **The confirmation race.** The provisional stack, built whole from its separate switchable patches, is the third arm; the last confirmed base is the base. Fresh jobs only: no trial from the pieces' own series is reused. Same job shape, same judge, level 2.
- `accepted`: the stack becomes the base for every leg, its pieces become `confirmed`, and it stays private. Any other outcome leaves the base as it is.
- **Under half the sum.** A stack that reads under half the sum of its parts is re-run with one piece removed at a time. The sum is taken over the pieces' own last values on this base. Why: pieces that summed to 1.15 read 0.73 together, and one piece read +1.3 alone and nothing inside the stack [F].
- PROPOSED, the take-out run: for each piece, a series with the stack without that piece as control and the full stack as third arm, so that the reading is the piece's worth inside the stack. `worse`: the piece is removed and the result may support a closure "inside this stack, on this base". `stopped` or `level`: the piece is removed from this stack and stays `provisional` with its own last value. Otherwise it stays.
- **Riders.** A rider is carried if the stack loses nothing with it. PROPOSED: one series with the stack without the rider as control and with it as third arm; the rider is carried unless the outcome is `worse`.
- **The daily race.** When idle, the whole stack is raced against the last independently confirmed one. A 5 % false-accept rate still lets errors accumulate; this race finds them. PROPOSED: an outcome of `worse` alerts the owner and changes nothing by itself.
- A `ceiling` or `trace` build is refused as a stack member (section 10).

How pieces reach the stack, and what happens to it on a base change, is in [05](05-work-lifecycle.md).

## 12. Protocol versions

Every job, trial, series and verdict carries the protocol version.

- The version is `protocol.version` in `pack.toml`; the pack must raise it when any field of its `[protocol]` table changes ([03](03-pack-interface.md#24-validation)). PROPOSED: it is also raised when the pack's `run` or the timing code of the evaluator-side agent changes, since either can move the score.
- **A new protocol version starts a new null history and re-confirms the champion.** The error bar falls back to the planning value with `spread provisional` until ten null jobs exist. Every open series is closed without a verdict. The champion's stack is raced again against its base.
- PROPOSED: the calibration panel is run again in full under the new version, since an offset measured under other rules may not hold.
- Old trials stay stored and can be queried. They never share a series, a null history or a verdict with new ones.
- Changing the protocol, the judge or a pack needs the owner. A change to the judge also needs a replay of all past verdicts.

Amended by D47 (any-goal judges). A new version of a judge is a new protocol version in every respect of this section: a new null history, which holds only the null jobs of series under that judge's lock, every open series closed without a verdict, the champion judged again. A change of a grader's model or tool version is such a change ([section 17.4](#174-versions)).

## 13. The calibration panel (D23)

The card only predicts the official machine. On our record it read one code lineage 2 to 3.5 units above it, and about 4 units of local gains read about zero officially [F].

**The panel** is a set of public trees with several known official scores each, timed on our card, at least two per code lineage:

- **in full when the lineage changes**, at level 1;
- **one job against the parent otherwise**, when a new public tree of a calibrated lineage appears. PROPOSED: as panel refresh, at level 6.

The output is an **offset per lineage and per evaluator, with its uncertainty**, stored in `calibration`, and a running table of local prediction against official result.

**Until a lineage is calibrated**, the card may reject a clear loss there (`worse` stands). It may not compare lineages, and it may not feed a release: `hx chance` refuses a tree of that lineage and names the reason (M0-T11). PROPOSED: a lineage is calibrated on an evaluator, under a protocol version, when a `calibration` record exists from at least two of its trees, each with at least two official scores and two local jobs.

OPEN: who names the lineage of a tree. PROPOSED: the owner labels the first public trees; a tree inherits the lineage of its parent; a structural rewrite is a new lineage only when the owner says so.

### 13.1 The numbers

The error bar of section 8 is known for differences inside a job, not for absolute levels. Local readings are therefore kept on one scale built from differences.

PROPOSED:

```
panel series for tree t:   base = the reference base B, copy, third arm = t (role panel), n_t jobs
D_t        = mean of d_j over those jobs               (section 8.2)
local_t    = level(B) + D_t
official_t = mean of the k_t official scores of t, taken in like conditions
offset_t   = local_t - official_t                      positive: our card reads high
```

- `level(B)` is fixed once per evaluator and protocol version: the mean score of the base arm over the jobs of the first panel run. Every later base gets its level by adding its measured difference to a base that already has one. That is what the "one job against the parent" gives. A full panel run starts the scale again.
- Per lineage `L` with `n_L` panel trees:

```
offset_L   = mean of offset_t over the trees of L
u_t^2      = s_official^2 / k_t + job_error^2 / n_t        what measuring left uncertain for tree t
error_L    = sqrt(1 + 1/n_L) * max( sd(offset_t), sqrt(mean of u_t^2) )
```

- `error_L` is the uncertainty of the offset **for one more tree of that lineage**, which is what a prediction needs. It is the `s_offset` of section 14. With two trees it rests on one difference; the floor keeps two trees that agree by luck from giving an error near zero.
- The calibration record of a lineage holds the means of `local_t` and `official_t`, `offset_L`, `error_L`, the trees and the series.
- Predicted official mean of a tree `x` of a calibrated lineage: `local_x - offset_L`.
- Two trees of different lineages are compared only through their predicted official means, with both errors.

**Worked example**, invented values on the toy scale, `s_official = 0.55`, `job_error = 0.25`, two jobs per tree:

| Tree | Official scores | `official_t` | `local_t` | `offset_t` |
|---|---|---|---|---|
| A | 4 | 1500.1 | 1501.9 | +1.8 |
| B | 3 | 1500.9 | 1503.1 | +2.2 |

`offset_L = 2.0`. `sd(offset_t) = 0.28`. `u_A^2 = 0.55^2/4 + 0.25^2/2 = 0.107`, `u_B^2 = 0.132`, root of their mean 0.35. `error_L = sqrt(1.5) * max(0.28, 0.35) = 0.42`.

### 13.2 The running table

Every prediction of an official mean is stored before the official result is known, and the result is added when it arrives (`prediction.recorded`, [02](02-data-model.md#58-the-public-side-and-releases-m2-m3-barread-from-m0)): tree, lineage, evaluator, predicted mean, its error, official mean, number of official runs, and their conditions. The margin widens when the two disagree: the misses enter `sd(offset_t)` as soon as the tree joins the panel.

M3-T01 uses this: leaving one tree out, its official mean must fall inside the predicted 90 % interval in at least 4 of 5 cases. PROPOSED: the interval is `prediction ± 1.645 * sqrt(error_L^2 + s_local^2 + s_official^2 / k)`, with `k` the number of official runs of the tree left out. The panel holds four trees after M0 and must hold at least five by M3.

## 14. `hx chance`

`hx chance <tree>` prints the chance that **one** official run of a tree passes, from the bench's own records and the bar read live (from M0). The release rule built on it (D39: `P_now`, `P_later`, `h`, the thresholds) is in [08](08-privacy-and-release.md).

```
P(one run passes) = (1 - b) * Phi( (m - bar) / sqrt(s_official^2 + s_offset^2 + s_local^2) )
```

| Term | Meaning | Source |
|---|---|---|
| `m` | the official mean of a public parent plus our measured difference to it | the parent's official scores; a series with the parent as base and the tree as third arm |
| `bar` | the official score one run must reach to pass. The bar and the promotion step are read live through the pack's `official read`, never from a local file: a local file once disagreed with the live rule by a factor of two [F] | live |
| `s_official` | the spread of one official run of unchanged code, bad draws left out | the public history, in like conditions |
| `s_offset` | the uncertainty of the offset: `error_L` of the tree's lineage on this evaluator | section 13 |
| `s_local` | the standard error of our measured difference: `job_error / sqrt(jobs)` | the series |
| `b` | the share of official runs that read far low; about one in ten on our record [F] | the public history |
| `Phi` | the standard normal distribution function | |

- `bar` in the formula is the score a run must reach. The pack's `official read` returns the live bar and the live step; [08](08-privacy-and-release.md#6-the-chance-to-pass) proposes `bar + step` as the pass mark, and this file follows it.
- The parent must be a public tree of the same lineage with known official scores. In the terms of section 13 this is `m = local_x - offset_parent`: the parent's own offset is used, and `error_L` says how far the tree's offset may differ from it.
- PROPOSED: with no such parent raced directly, `m = local_x - offset_L`.
- PROPOSED: until the release program estimates them from the public history ([08](08-privacy-and-release.md)), `s_official` and `b` are constants of the private pack repository. The conditions of every official run used are recorded, and a spread is taken only across like conditions.
- A rider adds nothing to `m`: the chance uses measured differences only.
- The command prints no chance, and says why, for a tree of an uncalibrated lineage, for a tree whose commit or binary is marked non-exact, when the bar cannot be read live, and for a pack without an official evaluator (M0-T05, M0-T11). A stored bar is never used in place of the live one.
- It prints the chance and every input above; the command line and exit codes are in [09](09-owner-controls.md#hx-chance). PROPOSED: it also prints the record id of each input, the number of jobs behind the difference, and the margin that an 80 % chance would need.

**Worked figures** [C], official spread 0.55, `s_local` taken as zero. An 80 % chance with `b = 0.1` needs `Phi(z) = 0.8 / 0.9 = 0.889`, so `z = 1.22`:

| Offset | `sqrt(s_official^2 + s_offset^2)` | Margin for 80 %, one run, `b` = 0.1 | One run, `b` = 0 (`z` = 0.84) | Two exclusive runs, `b` = 0 |
|---|---|---|---|---|
| known exactly | 0.55 | 1.22 * 0.55 = **+0.7** | +0.46 | +0.07 |
| uncertain by 0.5 | 0.743 | 1.22 * 0.743 = **+0.9** | +0.62 | +0.26 |
| uncertain by 1.0 | 1.141 | 1.22 * 1.141 = **+1.4** | | |

- Without the bad-draw term and with a perfect offset, a spread of 0.5 needs +0.4, +0.6 and +0.8 for an 80, 90 and 95 % chance; a spread of 1.7 needs +1.4, +2.2 and +2.8.
- Two exclusive runs share our errors (offset and local difference) and differ only in the official draw. The formula is in [08](08-privacy-and-release.md#61-several-exclusive-runs). The shared error does not shrink with a second run, which is why +0.26 is not half of +0.62.
- **An example end to end**, invented values, with the panel of section 13.1. Tree `x` was raced against its public parent B for 4 jobs: difference +1.15, `s_local = 0.25 / 2 = 0.125`. `m = 1500.9 + 1.15 = 1502.05`. The pass mark read live is 1501.50, so the margin is +0.55. The combined spread is `sqrt(0.55^2 + 0.42^2 + 0.125^2) = 0.705`; `z = 0.78`, `Phi = 0.78`; `P = 0.9 * 0.78 = 0.70`. An 80 % chance would need a margin of `1.22 * 0.705 = +0.86`.

M0 acceptance, from [M0](../milestones/M0.md): given a spread of 0.55 and one bad run in ten, the function returns about 80 % at a margin of +0.7 with an exact offset and at +0.9 with an offset uncertain by 0.5.

## 15. Health of the instrument

| Check | When | Catches |
|---|---|---|
| the copy in every job | always | a spread larger than planned; a hidden per-job error |
| the freeze of section 8.10 | at every job | drift of the null mean or spread |
| null races | idle time; at level 1 during a freeze | an unexplained freeze |
| the daily stack race | idle time | false accepts that accumulated |
| the running table of section 13.2 | at every official result | a card that misleads despite calibration |
| a planted slow build | M0-T04, and PROPOSED: again after every protocol change | a judge that cannot see a loss |
| card hours worked and lost, foreign processes seen, median wait | the morning view ([09](09-owner-controls.md)) | a card taken by others |

## 16. Acceptance tests that this file serves

| Test | What it checks here | Section |
|---|---|---|
| M0-T01 Null | resampled null jobs: at most 7 % accepted; both spreads printed; `spread provisional` below 20 null jobs | 8.3, 8.4 |
| M0-T02 Start-up trap | equal process age; a delayed copy is never `accepted` | 6.3, 6.4 |
| M0-T03 Planted gains | accepted shares within 5 points of the simulation; an early `stopped` creates no closure | 8.8, 9 |
| M0-T04 Sensitivity | a build slowed by about 1 unit is `worse` | 8.7 |
| M0-T05 Exactness | a build wrong in one output is never timed as a candidate; a ceiling build never enters a stack or a release | 3, 10.1 |
| M0-T06 Pinning | the pinned copy runs; a path outside the editable list is refused before queueing | 2 |
| M0-T07 Crash | adopt, collect or resubmit by job id; no partial trial in a verdict | 7 |
| M0-T08 Rebuild | the judge is pure, so a rebuilt view gives identical verdicts | 8.1 |
| M0-T09 Foreign process | wait and record; never signal | 5 |
| M0-T10 Backtest | byte-identical pairs from stored trials: at most 5 % accepted | 8.4 |
| M0-T11 Panel | an offset per lineage with its uncertainty; `hx chance` prints a chance or refuses | 13, 14 |
| M3-T01 The panel predicts | the 90 % interval of a tree left out | 13.2 |

## 17. Judges of several kinds

Amended by D45, D47, D50, D53, D56 and D57 (any-goal judges). The mechanisms are specified in [11-goals-and-judges.md](11-goals-and-judges.md); this section says how they meet the service described above.

### 17.1 What is fixed, and what a kind supplies

| Fixed for every kind, in the core | Supplied by the kind |
|---|---|
| the outcomes `continue`, `accepted`, `worse`, `stopped`, `level`, `unresolved` and `rider`, and what each may create (section 9) | what an entry, a trial and a job are |
| the looks after 2, 4 and 8 jobs; the thresholds of 2.0 standard errors | the reducer that turns the trials of one job into `d_j` and `c_j` (section 8.2 is the reducer `arms`) |
| the error bar from the null history, never from inside a job; the freeze | what a null job is |
| the job as the unit of evidence; selection is not evidence (section 8.9) | the origin of its verdicts |
| the purity of the rule: no clock, no file, no network, no model call | the stages that run before the rule: gates, detectors, the deciding metric, counters, tripwires |

The kinds are `program` (this file), `pairwise` and `blocks`. So the ledger, the scheduler and the release rule read the same words whatever the goal.

### 17.2 What the rule gains

Three additions to section 8. With their default values they leave every verdict of kind `program` unchanged, which M5-T01 checks by replaying all of them.

| Addition | Rule | Default |
|---|---|---|
| `reduce` in the plan | `arms`: section 8.2. `halves`: for `pairwise`, `d_j` is the mean over pairs of (the mean of the two half-panels - 0.5), and `c_j` the mean over pairs of (half A - half B) / 2 | `arms` |
| `se_floor` in the plan | `se = max(job_error / sqrt(n), se_floor)`. For `pairwise`, `se_floor = 0.5 / sqrt(distinct pairs that differ in the series)`. When the floor is at least `job_error / sqrt(n)` at a look, that look is the last: rows 5 and 6 of section 8.4 apply in place of rows 3 and 4 | 0 |
| tripwires in the plan | each has an id, a `max_loss` and a fixed reference, the level recorded at the lock. A deterministic wire trips on any excess over `max_loss`; a noisy wire when the excess is at least 2.0 of its own standard errors, from its own null history. A tripped wire gives `worse` before row 1, with `tripwire` on the verdict. While a noisy wire's loss is not below `max_loss` by the same margin, row 1 is skipped | none |

Stages never enter the rule. A failed gate refuses the job (`gate:<id>`), as a failed `check` does (`exactness`).

### 17.3 Origins and rungs

Every verdict carries the origin of its kind (`measured`, `graded`, `observed`, or `owner` when the owner grades; `graded` whatever the kind, when a graded detector or tripwire gave the outcome) and the rung of its deciding metric. The table of section 9 holds for `measured` verdicts on an outcome. What a verdict of another origin or rung may create is narrower: [11-goals-and-judges.md](11-goals-and-judges.md#8-origins-d50). In short: `graded` and `observed` close nothing; a verdict on a `local` metric leads to nothing outside the machine until its relation is `proven`, which for the first pack is D23 as it stands; a promotion needs the audit's `pass`.

### 17.4 Versions

A judge's life is `proposed > building > tested > locked > superseded`, or `rejected` ([11-goals-and-judges.md](11-goals-and-judges.md#61-the-life-of-a-judge)). The bench runs jobs under a judge that is not `locked` only for its suite and for `exploit` requests, and the verdicts of those create nothing.

The identity of a judge is its lock hash, `judge_lock`, on every series and verdict. A series never mixes two lock hashes. For kind `program` the lock covers the verdict rule's program, the `[protocol]` and `[verdict]` tables and the pack's `check` and `run`. PROPOSED: the rule's program is hashed as its source files, so that any change to the rule shows on the verdicts that follow it.

With a goal, a series and its verdicts carry the lock hash of the goal's judge; without one, the hash that the bench computes from the pack. The null history is keyed by evaluator and protocol version, and for a series tied to a judge by the lock hash too: only null jobs of series with the same lock count, so every new lock starts its own. Without a goal, a lock hash that changes without a new protocol version (a changed `check`, a rebuilt rule) marks the verdicts and resets nothing.

### 17.5 Relations

The offset of section 13 is the relation with slope 1 between a metric of rung `local` (the card's reading) and one of rung `outcome` (the official score), and "calibrated" is its state `proven`. Other goals fit a slope too, start `unproven`, and go `stale` ([11-goals-and-judges.md](11-goals-and-judges.md#102-relations)). D23 is unchanged for the first pack.

### 17.6 More reasons to freeze

Beside the drift of the null history (section 8.10), acceptances under one judge freeze, with an alert, for these reasons of `freeze.changed`: `agreement` and `drift` (a graded judge no longer agrees with the owner, or its known pairs moved), `divergence` (the audit failed two of the last five stacks that the working part confirmed), `issue` (the owner upheld a judge issue), `model_changed` (a grader's pinned version changed).

### 17.7 What M0 builds of this (D57)

`pack.toml` accepts `[judge] kind = "program"` and refuses any other kind. The bench computes the lock hash of section 17.4 at `pack.loaded`. Every `series.opened` and `verdict.recorded` carries `judge_lock`, and every `verdict.recorded` carries `origin: "measured"`. Nothing else of this section is built before M5.

## 18. A goal that is started with `hx`

Added on 2026-12-26. Nothing in this file holds for such a goal, and no rule or test in it changes. There the keeper measures with instruments of its own, and hx keeps what they print ([03](03-pack-interface.md#132-instruments)): no base and copy, no jobs, no error bar, no verdict. The owner, asked how often to measure: "it's not a rule, it depend on what judge the keeper will build". A keeper that needs repeated runs or a control writes them into an instrument.
