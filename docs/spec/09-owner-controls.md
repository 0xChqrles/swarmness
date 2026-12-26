# 09. The owner's controls

This file specifies what the owner can do and see: what the harness may do without asking and what it may never do alone, the reference of every `hx` command, the lease and the `STOP` file, the alerts, the heartbeat that is watched from outside, and the view the owner reads each morning. It elaborates section 12 of the [founding issue](../FOUNDING_ISSUE.md), with the commands its sections 11 and 14 name (`hx approve`, `hx chance`, `hx measure`, `hx doctor`, `hx test`, `import`), and section 5 of the [evidence appendix](../EVIDENCE.md) for the alerts. How `hx` reaches the supervisor is in [01-architecture.md](01-architecture.md), section 4.2; the events it writes are in [02-data-model.md](02-data-model.md), section 5.2.

`hx` is a placeholder name for the harness's own command. `./ask` is a different program: it is the leg's side of the file drop ([02-data-model.md](02-data-model.md), section 8).

## 1. Who decides what

**Without asking**, the harness may:

- build, check and measure;
- start legs inside pace and lease;
- wait out limits and move work between families;
- lift public pieces privately;
- close or reopen questions by rule.

**Never without the owner:**

| Action | The owner's command |
|---|---|
| submit | `hx approve` |
| push | none in the harness: only the release program pushes, and only an approved tree leaves |
| spend money | none: the harness has no way to spend. A rented card needs the owner's decision in advance, with a spending limit (D25, [Q9](open-questions.md#q9)) |
| use the reserve | a setting only the owner edits ([07-quota.md](07-quota.md), section 3) |
| lower a class | `hx class` |
| clear a vendor | `hx attest` |
| change the protocol, the judge or a pack | a commit by the owner; a change to the judge also needs a replay of all past verdicts |

A model's refusal, a question that failed twice and a lost sign-in also wait for the owner (section 7).

Amended by D42 (any-goal judges). From M5 the owner also states the goal, adopts its measurement plan, rates anchors, locks its judge, rules on judge issues and approves actions in the world. None of these is delegated to a program or to a leg. The commands, alerts and views for them are in [section 10](#10-goals-judges-and-actions).

## 2. Common rules of the command line

All of this section is PROPOSED, except where a decision is named.

- **Reads** open the ledger's view read-only and work with the supervisor down.
- **Changes** go to the supervisor, which is the only writer (D1): `hx` writes a request file into the control directory and prints the answer ([01-architecture.md](01-architecture.md), section 4.2). Every change is an event with `by: owner`.
- **Times** are stamped by the harness. A time the owner types (`--expires`) is an instruction, not a stamp.
- **Output** is plain text for a person. `--json` prints one JSON object instead.
- Nothing `hx` prints leaves the machine. Output may hold private data and is never pasted into a public place.

| Exit code | Meaning |
|---|---|
| 0 | done, or the answer was printed |
| 1 | refused, failed, or the answer is "no" (a failed test, a failed doctor item) |
| 2 | wrong command line |
| 3 | no answer from the supervisor in time. The request stands and is processed when the supervisor runs |

These are the exit codes of `./ask`, so one rule covers both programs. `hx test` uses only 0 and 1, as the founding issue requires.

## 3. Command reference

| Command | Effect | From |
|---|---|---|
| [`hx status`](#hx-status) | one screen from the ledger alone | M1 |
| [`hx measure`](#hx-measure) | measure a commit | M0 |
| [`hx chance`](#hx-chance) | print a tree's chance to pass | M0 |
| [`hx doctor`](#hx-doctor) | check the tools, the sign-ins and the owner's attestations | M0 |
| [`hx test`](#hx-test) | run a milestone's acceptance tests | M0 |
| [`hx attest`](#hx-attest) | record that a switch or a plan fact was checked | M0 |
| [`hx lease`](#hx-lease) | allow legs to start for a limited time | M1 |
| [`hx pause`, `hx drain`, `hx stop`](#hx-pause-hx-drain-hx-stop) | no new legs; finish current legs; end everything | M1 |
| [`hx supervisor`](#hx-supervisor) | run the supervisor in the foreground | M1 |
| [`hx pin`, `hx drop`, `hx ask`, `hx reopen`](#hx-pin-hx-drop-hx-ask-hx-reopen) | reorder, close, file or reopen a question | M1 |
| [`hx import`](#hx-import) | turn old notes into records | M1 |
| [`hx class`](#hx-class) | lower a class | M2 |
| [`hx approve`](#hx-approve) | approve one tree hash for release | M3 |
| [`hx tui`](#13-the-owners-screen) (`hx ui`) | the owner's screen: see everything above, and decide | M6 |

### hx status

```
hx status [--json]
```

| | |
|---|---|
| Reads | the view only. It never calls a tool, the evaluator or the official side |
| Writes | nothing |
| Works when | always, with the supervisor up or down |
| Exit | 0; 1 if the view does not match the event log and could not be rebuilt |

One screen, in this order (founding issue, section 12):

| Block | Content |
|---|---|
| champion | the public tree it stands on, the base, the lineage and whether it is calibrated |
| stack | each private piece with its last measured value, its error and the base it was measured on; pieces measured on an older base are marked |
| chance to pass | the last computed `P_now`, the pass mark it was computed against and when |
| open pools | by measured size, each with the state of its price (fresh or stale) |
| card | jobs in the queue, the median wait, hours worked and lost today, whether acceptances are frozen |
| quota | per vendor: provider state, each window's used share, reset time and distance to the pacing line; outside use |
| needs a decision | section 7 |

PROPOSED additions: the lease and its remaining time; pause, drain and `STOP`; whether the supervisor is running and the time of the last heartbeat; the age of each attestation; quarantined adapters.

Why a piece's base is shown: one piece fell from 1.3 to 0.33 units across three bases [F], and `P_later` needs that number ([08](08-privacy-and-release.md), section 7).

### hx measure

```
hx measure <commit> [--kind candidate|ceiling|trace] [--switch NAME] [--removes RESOURCE] [--blind-spot ID] [--base COMMIT] [--goal ID] [--wait]
```

| | |
|---|---|
| Does | what `./ask measure` does for a leg, for a commit the owner names: clean build, exactness check, then jobs in the queue |
| Reads | the commit in the harness's repository, the pack, the null history |
| Writes | through the bench: artifacts, jobs, trials, verdicts. From a terminal it belongs to no question; it belongs to the goal named with `--goal`, else to the only open goal, which is printed. With several open goals and no `--goal` the command exits 2 and names them. A ledger without any goal measures under the pack's own hash |
| Output | at once: the job id and the commit. With `--wait`: each look as it comes (`continue`, with mean, standard error and jobs used), then the verdict |
| Exit | 0 queued, or with `--wait` a verdict was reached; 1 refused (reason `path`, `build`, `exactness`, `marked_ceiling`, `blind_spot`, and for a goal `no_charter`, `no_judge`, `goal_closed`, `lock_mismatch`, `gate:<stage>`); 3 no answer in time |

- The default kind is `candidate`. `ceiling` needs `--removes` and marks the commit non-exact for ever (M0-T05).
- `--base` names the commit that the work starts from; without it the ledger's latest base is used. When none is recorded, a measure for a goal exits 2 and asks for `--base`, and one without a goal takes the commit's parent. A request that its goal refuses records no base.
- A commit, never a path: the service builds its own copy and runs that copy (M0-T06).
- Until 20 real null jobs exist, every verdict prints `spread provisional` (M0-T01).
- The verdict words are those of D22: `accepted`, `worse`, `stopped`, `level`, `unresolved`, `rider`. The rule is in [04-measuring-service.md](04-measuring-service.md).
- OPEN: [01-architecture.md](01-architecture.md), section 4.2, leaves open how a terminal of another OS user may run `hx`.

### hx chance

```
hx chance <tree> [--json]
```

| | |
|---|---|
| Does | prints the chance that one official run of this tree passes, from the lineage's offset and the live bar |
| Reads | our verdicts for the tree, the calibration of its lineage, the watcher's record of official runs; the live bar and step, through the pack's `official read` |
| Writes | the bar it read (`bar.read`). It changes no release |
| Output | `m`, the bar and step, the margin, `s_official`, `s_offset`, `s_local`, `b`, the chance for one run, and `P_now` with the number of exclusive runs |
| Exit | 0 a chance was printed; 1 no chance can be given, with the reason |

It prints no chance, and exits 1, when:

- the lineage is not calibrated (D23, M0-T11);
- the bar cannot be read live. A stored or local value is never used in its place;
- the tree holds a commit built as a ceiling arm (M0-T05);
- the pack has no official evaluator.

The formula is in [08-privacy-and-release.md](08-privacy-and-release.md), section 6. From M3 the output also says whether the release rule recommends this tree, and why.

### hx doctor

```
hx doctor [--tool claude|codex|agy] [--item D-NN]
```

| | |
|---|---|
| Does | runs the items D-01 to D-18 of [M0](../milestones/M0.md); for the owner's items it shows what is recorded and what is missing |
| Reads | the three tools, under the worker user; the attestations |
| Writes | one `doctor.recorded` event per item and tool, with the tool's version |
| Output | one line per item and tool: `yes`, `no` or `unknown`, and what was seen |
| Exit | 0 when no blocking item is `no` or `unknown`; else 1 |

- It makes a few very small calls on the real plans, so it is run with the owner's consent. These calls are not legs.
- It runs at every supervisor start and after any tool version change (D34). An adapter whose tool fails gets no work.
- It blocks M1.

### hx test

```
hx test m0|m1|m2|m3|m4 [<test id>]
hx test pack <directory>
```

| | |
|---|---|
| Does | runs the acceptance tests of one milestone, or one of them |
| Reads | the toy pack and the fixtures; for tests that need the real card or a real night, the recorded run in the ledger |
| Writes | nothing in the real ledger: tests use a ledger of their own |
| Output | one line per test: id, `pass`, `fail` or `not run`, and the reason |
| Exit | 0 if every test passed; else 1. `not run` counts as 1 |

The rules are in [docs/milestones/README.md](../milestones/README.md). `hx test pack` is PROPOSED in [03-pack-interface.md](03-pack-interface.md).

### hx attest

```
hx attest <provider> <subject> <value> [--note TEXT]
hx attest                                  (lists what is recorded and its age)
```

| | |
|---|---|
| Does | records that the owner checked a privacy switch, an overflow switch or a plan fact, with the date |
| Subjects | `plan_tier`, `account_verified`, `training_switch`, `overflow`, `api_credits`, `clearance` ([02-data-model.md](02-data-model.md), section 5.2) |
| Writes | one `attest.recorded` event. Its time is the event's time |
| Exit | 0 recorded; 2 unknown provider or subject |

| Attestation | What depends on it |
|---|---|
| `overflow off`, per vendor | without it no leg starts on that vendor (D30) |
| `training_switch off`, per vendor | without it the vendor sees only `open` work (D36) |
| `clearance private`, per vendor | the vendor may see `private` work. For Google this is [Q3](open-questions.md#q3) |
| `plan_tier`, `account_verified` | which windows the quota ledger expects ([07](07-quota.md), section 2.1) |
| `api_credits` | recorded only; the design uses none |

The program stores answers. It cannot check a settings page. No account name or address is stored.

### hx lease

```
hx lease <duration>          for example: hx lease 24h
hx lease off
hx lease                     (prints the remaining time)
```

| | |
|---|---|
| Does | sets the time until which legs may start. A new lease replaces the old one |
| Writes | `control.changed` with `control: lease` and its end time |
| Exit | 0; 2 for a duration that cannot be read |

Section 4 gives the rules.

### hx pause, hx drain, hx stop

```
hx pause [--provider claude|codex|agy]
hx resume [--provider ...]
hx drain
hx stop
```

| Command | New legs | Running legs | Queued jobs | Job on the card |
|---|---|---|---|---|
| `hx pause` | none | go on | go on | goes on |
| `hx drain` | none | finish | finish | finishes |
| `hx stop`, or the `STOP` file | none | ended within 30 seconds | stay queued in the ledger, not started | as [01-architecture.md](01-architecture.md), section 9, says |

| | |
|---|---|
| Writes | `control.changed` with `control: pause`, `drain` or `stop` |
| Output | what was running and what happened to it |
| Exit | 0; for `hx stop`, 1 if a process group was still alive after 30 seconds |

- `hx stop` ends every session within 30 seconds with the state safe: every leg's process group is gone, every clone is snapshotted, the ledger passes its consistency check (M1-T02). The order of the steps is in [01-architecture.md](01-architecture.md), section 9.
- PROPOSED: `hx resume` ends a pause or a drain. The founding issue names no command for it.
- PROPOSED: `hx pause --provider` pauses one vendor; it is how the owner switches a provider off.
- `hx stop` works with the supervisor down: it then only writes the `STOP` file (section 5).

### hx supervisor

`hx supervisor [--work DIR]` runs the supervisor in the foreground until it receives SIGINT or SIGTERM. It takes the pack, the repository and the work folder from its options, from HX_PACK, HX_REPO and HX_WORK, or for the first two from `$HX_HOME/pack` and `$HX_HOME/source.git`, and never from a default pack or the current folder. Exit: 0 stopped by a signal, 1 failed, 2 a setting is missing, 3 another `hx` command or supervisor holds the home. A repository that git does not know is a failure at the start.

- The work folder holds the legs' working copies.
- A leg starts only for a goal that is ready for it ([11](11-goals-and-judges.md#134-scheduling)).
- It registers no vendor yet, and says so in one line at its start: no leg starts. Questions, pauses and measures already queued go on; `hx measure`, `hx judge` and `hx goal` need the home, so the owner stops it to use them.
- Alerts are appended to `$HX_HOME/log/alerts.jsonl`.
- To run it unattended, install the unit that [`hx service print`](#12-account-pools-routing-and-service-units) prints.

### hx pin, hx drop, hx ask, hx reopen

```
hx pin <question> [--off]
hx drop <question> --reason TEXT
hx ask --kind account|build|lift|combine [--pool NAME] [--target NUMBER] [--class open|private] [--goal ID] TEXT
hx reopen <question or closure> --reason TEXT
```

| Command | Does | Writes |
|---|---|---|
| `hx pin` | puts a question ahead of the ranking; `--off` returns it to the ranking | a question event |
| `hx drop` | closes a question, with the reason `owner` | a question event. **No closure claim**: an owner's drop says nothing about the idea (D9, D13) |
| `hx ask` | files a question, origin `owner`. It passes the same duplicate and closure check as any other | a question event, or a refusal naming the duplicate or the closure |
| `hx reopen` | reopens a closed question, or files a `build` question with the named closure attached | a question event; the closure keeps its text |

- Exit: 0 done; 1 refused (unknown id, duplicate, already in that state); 2 wrong command line.
- `hx ask --goal <goal>` attaches the question to a goal. Without it, the only open goal is used and named in the answer; when several are open the command exits 2 and names them. A goal that is unknown or closed is refused with exit 1. A question of another goal is no duplicate.
- PROPOSED: the default class of `hx ask` is `private`. A question filed as `open` must rest on public material only, and the class check of the brief still applies.
- A pinned question still passes every check before a leg starts ([07](07-quota.md), section 8). Pinning reorders; it overrides no limit.

### hx import

```
hx import <notes file> [--dry-run]
```

| | |
|---|---|
| Does | turns old notes into price and closure records, each with its source line and the origin `read`, never `measured` |
| Reads | the file; nothing else |
| Writes | claims with origin `read`, class `private` (PROPOSED default) |
| Output | how many records were kept, dropped and downgraded, with the line of each dropped one |
| Exit | 0; 1 if nothing could be read |

- A record without a source line is dropped (M1-T04).
- An imported price is stale by definition until it is measured again on the current base (D11).
- The format of the notes file is the builder's choice and is described with the importer ([M1](../milestones/M1.md)).

### hx class

```
hx class <record> <class> --reason TEXT
```

| | |
|---|---|
| Does | lowers the class of one record. Only the owner can |
| Writes | `class.lowered` with the record, the old and the new class and the reason |
| Exit | 0; 1 for an unknown record. PROPOSED: also 1 if a source of the record is stricter than the new class, since a derived record takes the strictest class of its sources |

- Lowering does not travel: records derived from this one keep their class.
- PROPOSED: the same command raises a class, to `sealed` for example with `--to-family`. Raising needs no reason.
- A release lowers what it shows through the approval, not through this command ([08](08-privacy-and-release.md), section 10).

### hx approve

```
hx approve <tree-hash> --expires <time> [--if "chance >= 0.85"]
hx approve --revoke <tree-hash>
hx approve --standing on --expires <time> --if "chance >= <number>"
hx approve --standing off
hx approve                                   (lists staged releases and approvals)
```

| | |
|---|---|
| Does | approves one tree hash for release, with an expiry and optionally a condition (D40) |
| Reads | the staged release for that tree and its export report |
| Writes | `release.changed` to `approved`, with the approval |
| Output | the tree, the export report's summary (files, credits, what becomes `open`), the present chance, and whether the rule recommends it now |
| Exit | 0 approved; 1 refused: no staged release for this hash, the export report is missing, or the expiry is in the past |

- An approval for one hash never works for another.
- An approval sends nothing by itself. The controller sends when the rule recommends the tree and every guard holds ([08](08-privacy-and-release.md), sections 7 to 9).
- The standing rule exists and is off by default. PROPOSED syntax above; it always carries an expiry.

## 4. The lease

Legs start only under a live lease. The lease keeps a person answerable for the accounts and stops a forgotten swarm. It is our reading of prudent use, not something a vendor has approved ([10-risks-and-terms.md](10-risks-and-terms.md)).

| Situation | Behaviour |
|---|---|
| no lease, or the lease has run out | no leg starts; the reason `no_lease` is recorded (M1-T03) |
| the lease runs out while legs run | PROPOSED: as `hx pause`. Running legs finish; none starts |
| a parked leg's job ends without a lease | the verdict is stored; the leg is neither resumed nor replaced until a lease exists |
| measuring, the watcher, calibration | not bound by the lease: they use no vendor plan |
| `hx lease` again | replaces the end time. There is no automatic renewal |

- PROPOSED: an alert goes out 60 minutes before a lease ends while questions are open.
- PROPOSED: the end of a lease is a wall-clock time. A host that slept past it wakes to an expired lease.
- **After a clock jump or a network loss** the first-night table says "suspend leases". PROPOSED reading: no leg starts, and no claim of a leg on a question is taken away for looking hung, until the supervisor has reconciled its state and probed quota. The owner's lease itself is not extended.

## 5. The `STOP` file

A file named `STOP` in the harness's home has the effect of `hx stop`. It exists for the case in which the command cannot reach the supervisor.

- The supervisor looks for it on every pass of its loop. PROPOSED: at least every 5 seconds, so that the 30 seconds hold.
- While it exists, nothing starts: no leg, no job, no submission. At start-up the supervisor reconciles and then idles ([01-architecture.md](01-architecture.md), section 8).
- Only the owner removes it. PROPOSED: `hx stop` always creates it, so that a stop holds across a restart of the supervisor, and `hx resume` removes it.
- It needs no content. Its presence is the signal.

## 6. Alerts and the heartbeat

### 6.1 Alerts

One push channel carries all alerts. OPEN: the founding issue names no channel; it is a deployment setting.

PROPOSED rules:

- An alert carries a code, a short fixed text and a record id. It carries no statement, price, patch or name: the channel is a third party, and an alert is not an export.
- One alert per code and record, until the condition ends. A condition that lasts does not ring again every loop.
- Every alert is an `alert.sent` event, with whether it was delivered. An alert that could not be delivered is shown first by `hx status`.

The alerts of the first-night table ([EVIDENCE.md](../EVIDENCE.md), section 5), with PROPOSED codes:

| Code | When |
|---|---|
| `providers_all_waiting` | every provider waits for a limit or for pace |
| `limit_without_reset` | a limit with no reset time persists |
| `throttle_persists` | throttles go on after the back-off |
| `question_failed_twice` | the same question failed twice and was stopped |
| `refused_by_safeguards` | a model's safeguards refused a brief |
| `sign_in_lost` | class `AUTH`; the provider is disabled |
| `tool_denied` | class `DENIED`; the adapter is quarantined |
| `billing_guard` | an API-key variable or a missing overflow attestation; no leg starts |
| `tool_version_changed` | a tool updated itself; the adapter is quarantined |
| `restarts_repeated` | the supervisor was restarted repeatedly |
| `offline_long` | the host slept or the network was lost for long |
| `evaluator_held` | the card has been held by someone else for 60 minutes |
| `acceptances_frozen` | the null history drifted (D21) |
| `leg_tampered` | a leg tried to write where it may not |
| `disk_low` | the disk passed its watermark; new legs stopped |
| `release_refused`, `release_unknown` | a submission was refused, or its reply was lost |
| `heartbeat_missed` | sent from outside the supervisor (section 6.2) |

Further alerts named elsewhere in the founding issue or the specs:

| Code | When | Source |
|---|---|---|
| `release_recommended` | the release rule recommends a staged tree | D39 |
| `export_refused` | the export filter refused | D37 |
| `evaluator_taken` | the card is taken while a release needs a new measurement: at once | D25 |
| `bar_moved` | the bar or the step changed | section 11 of the founding issue |
| `quota_jump`, `leg_over_cap` | a leg used far more quota than its kind, or passed the cap | [07](07-quota.md) |
| `lease_ending` | 60 minutes before the lease ends | section 4 |

OPEN: D25 says the service alerts "at once" when the main card is taken, and the first-night table says "after 60 minutes" when the card is held by someone else. PROPOSED reading, used above: at once when a staged or approved release, or a release confirmation, is waiting for the card; after 60 minutes otherwise.

### 6.2 The heartbeat

A dead supervisor cannot report itself. So a heartbeat at a fixed hour is checked from outside the supervisor.

| Part | Rule |
|---|---|
| sender | the supervisor sends a heartbeat at the fixed hour and records `heartbeat.sent` |
| content | PROPOSED: the time, the supervisor's run id, and counts only (legs running, jobs queued, alerts not delivered) |
| checker | a small program that the supervisor neither starts nor restarts ([01-architecture.md](01-architecture.md), section 4). It knows the fixed hour |
| missed | PROPOSED: no heartbeat within 15 minutes of the fixed hour: the checker sends one push message, `heartbeat_missed` |
| test | the supervisor is killed and not restarted; the checker notices and sends one message (M1-T01u) |

- PROPOSED: the fixed hour is a setting, and more than one a day may be set. One a day means that a death can go unnoticed for up to a day; the owner chooses.
- OPEN: where the checker runs. On the same host it notices a dead supervisor and not a dead host. This is part of [Q4](open-questions.md#q4).
- The OS service manager restarts a killed supervisor. The heartbeat is for the cases it does not cover: a host that is off, asleep or cut off, and a supervisor that runs and does nothing.

## 7. What waits for the owner

`hx status` lists these under "needs a decision". Nothing in this list is decided by the harness.

| Item | Why it waits | The owner's move |
|---|---|---|
| a refusal by a model's safeguards | it is never rephrased automatically | reassign the question to another family, or drop it |
| a question that failed twice | the harness does not loop all night | `hx reopen`, `hx drop`, or file it differently |
| a lost sign-in | the harness never signs in | sign in under the worker user, then `hx doctor` |
| a quarantined adapter | a tool changed or denied a call | look, then `hx doctor` |
| a missing or old attestation | no `private` work, or no leg at all | `hx attest` |
| a release the rule recommends | only the owner approves | `hx approve`, or wait |
| a release in state `unknown` or `refused` | nothing is retried blindly | look at the public list |
| a leg over the cap | the kind is held on that provider | raise the cap, or leave it |
| acceptances frozen | the instrument drifted | let the null run explain it; a change to the judge is the owner's |
| the card taken | a rented card needs a decision made in advance | [Q9](open-questions.md#q9) |
| a lease about to end | no leg starts without one | `hx lease` |
| a request to lower a class | only the owner lowers | `hx class` |

## 8. The morning view

A generated file, written at a fixed hour and whenever the owner asks. It answers "what happened since I left" without a question to any agent.

| Section | Content |
|---|---|
| verdicts | each verdict since the last view: question, outcome, mean, standard error, jobs used |
| closures | each new closure with its reason, the exact form tested and its scope; each reopening |
| open pools | by measured size, with the state of each price |
| the harness's score | confirmed gain per card-hour, for the period and running |
| the card | hours worked, hours lost and why (held by others, void jobs, tooling) |
| quota | used per vendor and window, outside use, limits and throttles met, points per leg by kind |
| the instrument | null-arm health: the last ten copies against the planned spread; freezes |
| prediction against result | local prediction against official result, for our runs and the panel |
| needs a decision | section 7 |

- It is built from the ledger alone, like `hx status`, so it can be rebuilt for any past morning.
- It is `private`. It is never exported and never sent through the alert channel. The push message says only that it is ready.
- PROPOSED: it is written as a Markdown file per day in the harness's home, and `hx status --morning` prints the latest.
- PROPOSED: every number carries its record id, as in a brief (D28).

## 9. What is still open

| Point | Where |
|---|---|
| a terminal of another OS user running `hx` | [01-architecture.md](01-architecture.md), section 4.2 |
| the command for the reserve and for pacing settings | [07-quota.md](07-quota.md), section 3 |
| the alert channel; where the heartbeat checker runs | section 6; [Q4](open-questions.md#q4) |
| when the card's loss alerts at once | section 6.1 |
| the meaning of "suspend leases" for the owner's lease | section 4 |
| an owner's override of the release rule | [08-privacy-and-release.md](08-privacy-and-release.md), section 8 |

## 10. Goals, judges and actions

Amended by D42, D43, D47, D51 and D54 (any-goal judges). This section adds the owner's controls that [11-goals-and-judges.md](11-goals-and-judges.md) needs. All command lines are PROPOSED; they are built in [M5](../milestones/M5.md) and follow the common rules of section 2.

### 10.1 Who decides what

**Never without the owner**, beside the table of section 1:

| Action | The owner's command |
|---|---|
| state a goal, or change it | `hx goal new`, `hx goal amend` |
| accept what the goal means in numbers | `hx judge adopt` |
| rate an anchor pair, a fresh pair or a promotion check | `hx rate` |
| let a judge give verdicts | `hx judge lock` |
| rule on a judge issue, or declare an exploit a blind spot | `hx judge rule` |
| send or hand over an action in the world | `hx approve <action-hash>`, `hx act done` |
| attest that a platform's terms permit an action through an interface | `hx attest <provider> action_terms <value>` |

**Without asking**, the harness may also: file and schedule the three kinds of question about a judge, run the suite and the gaming test, start grading sessions inside `grading_share`, freeze acceptances, read observations, fit relations, and stage actions. It may not go on accepting under a graded judge once the owner's ratings have run out.

### 10.2 Commands

| Command | Effect | Writes |
|---|---|---|
| `hx goal new <charter.toml>` | records a charter. `hx goal new --from-pack` writes the implicit charter of a pack with an official evaluator, for the owner to confirm | `charter.recorded` |
| `hx goal show [<goal>]` | the statement, the horizon, the done rule and the distance to it with the record it comes from, as `hx goal close` finds it, the budget lines used, the judge and its state, relations and their state. For a goal in the world it prints a chance only from a forecast that is `proven`; otherwise "no chance", with the reason | nothing |
| `hx goal amend <goal> <charter.toml>` | changes a charter. A change to done, actions, forbidden or limits supersedes the judge | `charter.changed` |
| `hx goal close <goal>` | ends a goal as `done`, `ended` or `stopped`. For `done` the command finds the record itself, prints it and stores it in the event. It exits 1 when no record meets the done rule, when a record named by the owner does not exist, or when a typed value differs from the record | `charter.changed` |
| `hx judge list`, `hx judge show <judge>` | states, the suite's report, trust, audit uses, open exploits and issues. `show` also says when a judge was locked before packs were tied to it, and what to do then, when the best version was only judged by an earlier version, and for `pairwise` and `blocks` that no command gives verdicts under this kind yet and its limits are not read | nothing |
| `hx judge plan <goal> <plan.toml>` | validates and records a measurement plan that the owner supplies, and prints its cost and its id. It adopts nothing. A refused plan is not recorded | `plan.recorded` |
| `hx judge adopt <plan>` | the owner accepts one plan as the meaning of the goal | `judge.changed`, `charter.changed` |
| `hx judge test <judge>` | runs the suite now, and for `program` prints its twelve tests with their reasons and the seed. Exits 1 when a test failed or was not run. A judge that is `locked`, `superseded` or `rejected` is refused before anything is written: a change needs a new plan | `judge.tested` |
| `hx judge lock <judge>` | exits 1 unless the state is `tested`, and when no program of the plan reads a `[[limit]]` of the charter, which it names, whatever the kind. For `program` it also refuses a report that does not name the twelve tests, shows one that failed or was not run, or was made on other files. A judge that is `locked`, `superseded` or `rejected` is refused: a change needs a new plan. When the goal already has a locked judge, the new one replaces it ([11](11-goals-and-judges.md#75-a-new-version-of-a-judge)); the command then says how many series it closed, and that the best version has not been judged again until it has. It shows the blind spots, the declared exploits, the exploits that the plan names without a guard (which count as declared), the files of the pack that the lock does not cover and the audit's size by source, and refuses an audit with no source that no leg wrote | `judge.changed`; the pack's `judge.lock` |
| `hx judge rule <issue or exploit> --uphold or --dismiss` | the owner's ruling | `claim.changed` or `exploit.changed`; `freeze.changed` |
| `hx rate [--set <id>] [--minutes N]` | shows blind pairs to the owner: anchors, fresh pairs, promotion checks. Two items, no source, a seeded order; the answer is `a`, `b` or `tie`. It stops at the charter's minutes | `rating.recorded` |
| `hx approve <action-hash> --expires <time>`, `hx approve --block <block-hash> --expires <time>` | as for a tree hash ([08](08-privacy-and-release.md#144-approval-of-an-action)) | `action.changed` |
| `hx act list`, `hx act done <action> --id <outside-id>` | what waits; a manual action was carried out | `action.changed` |
| `hx observe import <file>` | readings from the owner's own export | `observation.recorded` |
| `hx test m5` | the acceptance tests of [M5](../milestones/M5.md) | nothing in the real ledger |

- `hx attest` gains the subject `action_terms`, per action type.
- Exit codes are those of section 2. `hx judge lock` and `hx goal close` exit 1 with the reason when they refuse.
- No command rates for the owner, and no flag skips a test of the suite.

### 10.3 Alerts

PROPOSED codes, under the rules of section 6.1.

| Code | When |
|---|---|
| `plan_awaits_owner` | a goal has no adopted plan. It names `hx judge plan` when no plan is recorded, else `hx judge adopt` with the plans to choose from |
| `judge_awaits_lock` | a judge is `tested` |
| `judge_issue` | a judge issue passed its check and waits for a ruling |
| `ratings_needed` | pairs wait for `hx rate`: anchors, fresh pairs or a promotion check |
| `agreement_low`, `judge_drift`, `divergence` | acceptances under a judge froze for that reason |
| `audit_uses_spent` | a judge version used its last audit answer |
| `action_awaits_approval`, `action_unknown` | a batch of actions waits; a send had no readable reply |
| `metric_unexplained` | an observed number jumped with no action behind it |
| `relation_stale` | a relation went stale |
| `goal_budget_spent`, `horizon_reached` | a budget line of the charter is used up; a goal reached its horizon |

### 10.4 What waits for the owner, and what the views show

"Needs a decision" (section 7) gains: a charter without an adopted plan; pairs to rate; a judge to lock; an exploit or an issue to rule on; a promotion check; actions to approve or to carry out by hand; a goal at its horizon.

`hx status` gains one block per goal: the statement, the horizon, the done rule and the distance to it; the judge, its state, its trust and its audit uses; relations with their state; actions by state; the owner's minutes used this week.

The morning view gains: the judge's health (the known pairs of the last ten jobs, agreement on the latest rated pairs, the gap between working part and audit); graded prediction against the owner's result; predictions against observations for each relation; actions sent, handed over and refused; the approval canary's record.

## 11. Strategist, feed and debriefs

Amended by D59 to D64 (strategic partner and owner loop). All command lines below are PROPOSED and built in [M6](../milestones/M6.md).

### 11.1 Commands

| Command | Effect | Writes |
|---|---|---|
| `hx feed [--goal ID] [--since TIME] [--follow] [--json]` | chronological read-only stream of leg outcomes, verdicts, unembargoed cards, `surprises`, base promotions, closures and waiting proposals; works with supervisor down | nothing |
| `hx leg debrief <leg>` | opens a direct interactive 1-on-1 with a `closed`, `waiting` or `lost` leg (resuming its session with `./ask measure`/`done` disabled, or falling back to a read-only interactive session seeded with `brief.md`, diff, `result.json` and verdicts); refuses `running` legs | `debrief.recorded` |
| `hx talk [<goal>]` | opens an interactive conversation with the goal's persistent strategist, loaded with the latest notebook and unread ledger events since its last wake-up | `strategist.woke`, `strategist.noted`, `proposal.changed` |
| `hx proposal list [--goal ID]` | lists strategist proposals waiting for owner confirmation | nothing |
| `hx proposal accept <id>` / `reject <id> [--reason TEXT]` | applies a staged strategist proposal (as owner-confirmed) or rejects it | `proposal.changed` (and target question event on accept) |
| `hx strategist status [<goal>]` | prints enabled state, mode (`propose`/`file`), provider, `strategist_share` used, last wake-up, notebook hash, and unsteered lane id | nothing |
| `hx strategist enable|disable <goal>` | switches the optional strategist on or off for one goal | `charter.changed` |
| `hx strategist mode <goal> propose|file` | sets whether strategist questions stage as proposals or file directly up to the daily cap | `charter.changed` |
| `hx strategist reset <goal>` | compacts and restarts the strategist's rolling session from its ledger-anchored notebook | `strategist.noted` |
| `hx test m6` | runs the acceptance tests of [M6](../milestones/M6.md) | nothing in the real ledger |

### 11.2 Alerts and views

- New PROPOSED alert codes: `strategist_digest` (scheduled digest ready), `strategist_discovery` (strategist flagged a high-signal verdict or unsteered-lane surprise), `proposal_awaits_owner` (one or more proposals waiting in `propose` mode).
- `hx status` adds waiting proposals under "needs a decision" and reports interactive `hx talk` / debrief minutes beside rating minutes.

## 12. Account pools, routing and service units

Amended by D65 to D68 (account pools and routing). Full specification in [13-account-pools-and-routing.md](13-account-pools-and-routing.md). All command lines below are PROPOSED and persist through `control.changed` (`slot:<id>`, `routing_rule:<id>`, `fleet:config`) and `attest.recorded` (`attest:<slot_id>:<subject>`):

| Command | Effect | Writes |
|---|---|---|
| `hx slot list` | lists configured provider slots (or default `*:default` fallback slots), `share_pct`, reserve, `enabled`, `max_concurrent` and attestation state | nothing |
| `hx slot add\|share\|enable\|disable\|remove` | manages named subscription slots and per-slot `%` quota share (`0.0..=100.0`, default `85.0`) | `control.changed` (`slot:<slot_id>`) |
| `hx route list\|set\|clear\|explain` | manages and dry-runs explicit task-type `RoutingRule` overrides (`fallback: auto\|wait`); unsteered lanes remain exempt (D62) | `control.changed` (`routing_rule:<rule_id>`) |
| `hx fleet [--max-legs N] [--auto-balance true\|false]` | inspects or adjusts `FleetResourceConfig` (`max_total_legs`, `auto_balance`) | `control.changed` (`fleet:config`) |
| `hx proposal accept <id>` | when `<id>` is a strategist `route` proposal (D67), persists the resulting `RoutingRule` as owner-confirmed | `control.changed`, `proposal.changed` |
| `hx service print --systemd\|--launchd [--work-dir DIR]` | prints ready-to-install Linux `systemd` or macOS `launchd` supervisor unit templates (D68). The unit sets `HX_WORK` from `--work-dir`, else from `HX_WORK`, else `$HX_HOME/work`. `systemd` does not restart after exit 2 or 3. The `launchd` output goes to `$HX_HOME/log/`, which must exist before it is loaded | nothing |

## 13. The owner's screen

All of this section is PROPOSED. `hx tui` (alias `hx ui`) shows the ledger as one full-screen picture and lets the owner answer what waits for them. It adds no power: every change it makes is one that a command of this file makes too, written as an event with `by: owner`.

```
hx tui [--demo] [--refresh-ms N]
```

`--demo` opens an invented ledger in a temporary directory, which is deleted on leaving. Without a terminal on both ends the command refuses and names `hx status` and `hx feed`.

### 13.1 Rules

- **Looking never writes.** The view is opened read-only, needs no lock and works while the supervisor runs. Moving, scrolling, searching and changing screens never append an event.
- **Two steps to decide.** The first key gets a decision ready and the last line says in words what Enter will do; Enter does it, Esc, another key or ten seconds let go of it. A decision is bound to the record that was shown, by its id and, for an approval, by its hash. It is never bound to a place in a list. `hx stop` is the exception: `S`, then `y`.
- **After an answer, a pause.** When the item in front goes away, its neighbour comes forward and no key counts as an answer for 0.4 s.
- **Paste is text.** Pasted text goes into the text being written, or nowhere. It is never a command and never sends anything.
- **What was typed is kept** until it is recorded: closing the text, changing screens, a refusal or a lost supervisor keep the draft. It is not kept after `q`.
- **Sealed stays sealed.** What is under embargo (D26) is counted, never shown, on any screen, in any search and in the replay. Legs of kind `break` do not appear. A blind pair is shown without lineage, model, family, source, purpose or canary ([11-goals-and-judges.md](11-goals-and-judges.md)).
- **Only measured numbers.** Gains that were measured apart are never added up. A total is shown only when the whole tree was measured. What was measured on an older base says so. Unknown is written as unknown.
- **A failed read is said.** The last picture stays, with its age, until a read succeeds.
- **Nothing depends on colour alone.** Each colour comes with a shape or a word. The screen follows `NO_COLOR` and terminals with 256, 16 or no colours. `HX_TUI_MOTION=off` stops all movement; without it the picture comes to rest by itself when nobody touches it.
- Text from the ledger is stripped of control characters before it reaches the terminal.

### 13.2 Screens

Each screen answers one question with one sentence, and under it stands one list or one picture. What else there is stands behind Enter. Ids, errors, hashes and clock times are on the page of a record, not in the lists. Colour marks only what is out of the ordinary: a real gain, a surprise (`✦`), what waits for the owner, what is stopped.

| Key | Screen | Its question | Shows |
|---|---|---|---|
| `1` | Goal | how far are we, and what is still to do? | what the goal itself allows to say. **With at least one ceiling** (a claim of kind `price`): each pool as a hill. Its height is the ceiling, the lit part is gain already won, the sea is as rough as the instrument's error, mist covers what is sealed. At most three hills carry a name and one number. One line tells about the hill in front. Space replays the past. **Without a ceiling**: one sentence, a bar where the outcome was read outside or counted by the judge without error, and one list, what is to do and what was kept. Only the goal in front is shown: two goals share no list and no scale |
| `2` | Feed | what happened since I last looked? | one line per result, newest first, with a mark where the owner left. `f` adds measured ceilings, closed ideas and notes; `/` searches all of it |
| `3` | Decide | what do you need from me, and what happens if I say yes? | section 7 as one ranked list: alerts, approvals, proposals, blind pairs. The item in front says what follows from a yes, what it costs and what it rests on, with the answers right under it. An approval shows its hash whole, and is accepted only once the hash has been on screen. An action that was handed to the owner stays here until it is done. A release lists the files it sends. A measurement plan is shown with what it checks, when the goal is done and what it cannot see; the answer is the command, for the owner to run. While no plan is valid, nothing is asked. A rating records the seconds since the pair was first shown, 300 at most |
| `4` | Strategist | what does my strategist think we should do next? | the conversation with the strategist (D59). Above it, always, the facts written by the program ([12-strategist-and-owner-loop.md](12-strategist-and-owner-loop.md), D64): folded into one line that starts with what is out of order, unfolded by `f`. Left and right go from one cited record to the next, each with its origin. `n` shows the notebook |
| `5` | Legs | who is working right now, and on what? | the legs at work, then the finished ones behind one row. A leg opens to one page: its work, its brief and its debrief |
| `6` | System | can the swarm work right now, and if not, what do I do? | seven rows, each of which opens to its controls: lease (2 to 48 h), work (pause, resume; `:` also finds drain), plans with their share in steps of 5 % and the routing rules, legs at once (1 to 16), measuring (drift, frozen judges, the current version), the strategist (on or off, asks first or files itself, fresh start), the checks of the doctor |

**One goal is not another.** The words follow the goal's judge and the origin of each result, never the name of a pack. A graded result is a share of blind pairs (`preferred 83 %`), any other is a number in the unit of the pack that judged it (`+12 follows`), and a plain number where the pack names no unit. The sentence of the first screen is, in this order: the state of a closed goal; for a draft, who is working out how to measure it or how many plans wait for the owner; for a judge that is not locked, that nothing counts yet; the distance to the done rule, where its metric was read outside, or where the deciding stage of the adopted plan counts it upwards, without error and in a unit (then it is the best accepted score that the judge in use gave to a question of this goal, and a full count still says that only the owner can call it done, with what the plan says it cannot see); how often the owner preferred the newest version; else how many questions were kept and how many are left. A measured score that has an error, and a done rule of origin `owner`, show no distance.

Keys mean the same on every screen: arrows move, Enter opens what is in front or does what is ready, Esc goes back. `a` and `x` get a yes or a no ready in Decide. A click chooses a row and a second one opens it; what a click got ready is done by a later click, not by a double click.

Everywhere: `1` to `6` or Tab change screens, `d` goes to Decide, `?` lists the keys of the screen in front, `:` or Ctrl+P finds a record or an action, `!` shows past messages, `S` stops everything, and clears a stop (its `y` counts only after 0.6 s), `r` reads the ledger again, `y` copies the id in front, `M` gives the mouse back to the terminal, `q` leaves. In the demo `t` makes the next thing happen. The page of a record says what it is, its number with its error, why the judge ruled so, and what it rests on; `m` shows the rest.

- Talking to the strategist and debriefing a leg answer in the demo only, through a stand-in that says so. On a real home the two keys say that `hx talk` and `hx leg debrief` have no live session yet; nothing is started or written.
- A fresh start of the strategist needs the ledger, so it is offered only while the harness is not running.
- The screen cannot start the harness. When it is down, the screen says so.
- The moment the owner leaves is kept in `$HX_HOME/tui-seen.json`, for "since you left". It is not part of the ledger.

## 14. The window of `hx`

`hx` without an argument opens one window on one goal in the current project (2026-12-26). The owner asked for a personal alpha made of basic primitives, with calm screens: so this window does not extend `hx tui`, which stays as section 13 describes it. Until there is a goal it asks one question at a time. From the first message on it has parts, on the word of the owner: "once you send the keeper first prompt you enter the real UI, you have all the tabs available to see the settings, the usage on the right or somewhere else whatever, the workers too on a sidebar, the dashboard pinned somewhere too". It shares its colours, its parts and its text field.

**What it may do.** The owner says something, stops and goes on, connects and selects accounts, picks the keeper, starts something new, or leaves. There is nothing to approve: the owner said "I'm not approving anything, the keeper is me basically, I trust him, and if I want to be more involved I ask him to delegate me more decisions". What is said and the end of a goal go to the supervisor, or under its lock when none runs, as an event with `by: owner` (`Say` and `End` of `owner_decisions.rs`). The window starts the supervisor of an open goal when none runs, unless the goal is stopped. Closing the window changes nothing. After a login the work goes on without it ([01](01-architecture.md#45-the-processes-of-hx)).

### 14.1 Rules

- **Looking never writes.** The rules of 13.1 on this, on text that was typed and on pasted text hold here too.
- **Typing always talks to the keeper.** No letter is a command. In Workers, Instruments and Settings a letter or a paste opens the chat and goes into the field. Only where something is chosen by itself, such as the boxes of the accounts and the keeper page, letters do nothing.
- **Enter on the empty field does what the screen offers**, and only what has been in sight for 0.6 s: an Enter meant for the screen before does nothing. This takes the place of the two steps of 13.1.
- **Nothing that was typed is lost.** While something is on its way the owner can write on, and what did not arrive comes back into the field. A paste that is longer than the field holds is said to be. Up and Down move in the text, and from its first and last line in the talk.
- **hx says what an instrument printed and never what it means.** It shows the last line, word for word.
- **Colour** marks what is blocked or failed, the lines that come into a file and those that go, and code within a text. Each vendor has one, on its accounts and on what is at work with them. A used part of 75 % and of 90 % stands out (PROPOSED). The words say the same.
- **Something turns** beside the sentence while an agent is at work.
- **The mouse** opens what it presses: a part at the top, a worker, an account list, the dashboard; in the settings a first press chooses and a second one does it. The wheel scrolls. What is marked in the talk or in the work of a worker is copied when the button is let go. The terminal's own selection still works with its key for that (Option in iTerm2). The keyboard can do all of it.

**Esc** on the chat stops the keeper, when it is at work: no worker and no call. It says "I stopped thinking. Tell me how to go on." and waits for the owner ([12](12-strategist-and-owner-loop.md), section 15.4). **Esc twice**, within 2 s (PROPOSED), lists what the owner has said, the newest first and the goal last. Enter on one puts it into the field to be changed, and the talk shows only what stays; Enter then sends it from there, and Esc leaves everything as it was, with what stood in the field before. Everywhere else Esc goes back one step, and from a part to the chat.

**A new line** is Shift and Enter where the terminal can tell it from Enter: hx asks it once and then switches the keyboard protocol of kitty on. Elsewhere it is Ctrl+J. The keys at the foot name the one that works.

**Tab** goes to the next part, and Shift and Tab to the one before. While there is no goal it opens a small panel instead: `Go back`, `Accounts`, `Keeper`, `Leave`.

**Stop** ends every agent and every call at once. Then each instrument in use may run its `stop`, for at most 2 minutes, and its service ends ([03](03-pack-interface.md#135-services)). So the page is offline while the goal is stopped, and back at the same link when the owner goes on.

### 14.2 Screens

| Screen | When | Shows |
|---|---|---|
| Accounts | none is selected, from the panel, or as a part | "Which accounts may I use?", "Switch off paid extra usage in the settings of each account first: hx cannot do that for you.", and two parts. "Your accounts": every account on record with a box, `[x]` or `[ ]`, with the address that it is signed in with, and a bar of what is used of its fullest limit. Before the tool has said the address it is "connected", or "on this Mac" for the sign-in that a tool had here before hx. The tools are asked when the list is in sight, and again after 5 minutes (PROPOSED). In a narrow window the bar goes first, then the address is cut. "Add an account": one row for each vendor. Under them what agents can do: "Agents work under your own user, with full access to this Mac and the network. Nothing asks you first." The space bar selects and deselects, Enter goes on; on a row to add, and on a selected account that is signed out, Enter opens the sign-in. A new account is selected, and the cursor is on it. Boxes count when the owner goes on, and one account that is signed in has to be selected. Esc goes back without a change when the owner opened the list. Boxes that are not saved wait when the owner looks at another part, and it says so. A keeper that was chosen and not saved is dropped then, and it says that too |
| Taking an account out during work | the owner goes on, and agents of this goal are at work on an account that they deselected | "The keeper and 2 workers are at work with Claude 1. What they have done is kept either way.", and `Let them finish`, `Stop them now, in every project`, `Go back`. What stops is in [13](13-account-pools-and-routing.md), section 9 |
| Keeper | from the panel or the settings | "Who is the keeper?", with what holds now, also when the keeper named it, in three rows: the account (any, any of a vendor, or one), the model and the effort. Left and Right change a row, Enter saves, Esc goes back. The models and efforts are those that the tool lists, asked when the screen opens; "The usual one" names none. In Antigravity the effort is a part of the model's name |
| Goal | no open goal | "What do you want?", the field, where the work starts, with what is not in it, and who the keeper is. While something is typed the keys name the one for a new line |
| The parts | there is a goal | a line at the top with `Chat`, `Workers` (with the number of those at work), `Instruments`, `Accounts` and `Settings`, and at its right the link of the dashboard; under it the part in front |

**The dashboard** is an instrument `page` with a `serve` that is in use while the goal is not stopped. Its link, `http://localhost:4711`, stands at the top of every part, or only "Dashboard" where there is no room for it; a press opens it in the browser. When `services/page/trouble` has a line, "Dashboard is down" stands there and the line itself in the settings: a page is optional, so its trouble hides nothing of the work.

**Chat.** The talk takes the whole width, the oldest first, and the end is in sight. The wheel, Page Up and the arrows go up in it; what comes meanwhile moves nothing that is read, and a small sign says how much is below. End, or what the owner says, brings the end back. In it stand, in their order:

- the goal and what the owner said, on a lighter ground, and what the keeper said, with its lists, headings and code;
- what the keeper did, read from the raw stream of its tool while it grows ([06](06-adapters.md#12-what-a-session-does)): "Ran cargo test" with the first 3 lines that it printed, or the last 6 when it failed; "Edited app.py +3 −1" with up to 12 lines of the change; "Wrote notes.md 42 lines"; "Read 5 files" for files that were read one after the other; any other tool by its name. What still goes on is in the present, "Running cargo test", in the colour of the account. **Ctrl+O** shows all of what was printed and changed, and less again, and keeps the step in sight. The command with which the keeper told the owner something is left out when it does nothing else: its words are there. A step has no time in the stream that hx trusts: it stands after what was there when the window first saw it, or after what was said before it when the window was closed;
- how each session of the keeper ended: "Claude 1 worked for 3m 12s, 24.1k tokens and 310.0k from its cache.", and why, when the owner stopped it, it failed, or the account was used up. What woke the keeper stands before it, when it was not the owner;
- each task that ended, with the first lines of what its worker said, and each instrument that was set or dropped, in one line.

What the owner took back by going back is not shown, nor what the keeper did after it; a window that was closed meanwhile leaves out every step of which it cannot tell. Of the sessions before the last 5 only what was said is shown (all numbers PROPOSED). Tokens are as the tool counts them: read anew and written, and apart from them what came from the cache.

Under the talk stand the sentence of 14.3, with the time and the tokens of the keeper while it thinks, and the field. **Beside it**, in a window of at least 104 columns (PROPOSED): the keeper with its account, model and effort; each worker at work (`●`) with what it does right now, and each task that waits (`○`); how much of each account is used; and the last result, "Last result, t3.2: 41 of 44 checks pass": the last call that had a version and ended by itself, and no other. In a narrower window the tasks, the last result and how much of each account is used stand under the sentence.

**Workers.** Every task: those at work, those that wait, and those that are over, the newest first. Beside the list, or under it in a narrow window: who is on the chosen one, for how long and with how many tokens, what it was asked, and what it does, in the same words as the talk.

**Settings.** The keeper, `Stop` or `Go on`, `Open the dashboard`, `End this, start something new` (it cannot be undone, so its words say it), `Leave, work goes on`. What is chosen stays chosen when a row appears; when it is gone, Enter does nothing.

**Instruments.** Every set, the newest first, each with its name, its time and the text that came with it, those of dropped ones too. Enter on one shows what changed since the set before of the same name, as `diff -ru` says it, and then its files as text. A link is shown as `-> ` and where it leads, and is not followed: it may lead out of the instrument. It only reads. The owner: "I just have to be aware of that, but I'm not accepting or refusing at harness level, but at the agent level".

### 14.3 The sentence

The first row that applies.

| When | Sentence |
|---|---|
| stopped | "Stopped. Enter goes on." |
| trouble | the line in `log/trouble` while no engine runs, else "Less than 1 GB is free. I go on when there is room." (PROPOSED: the window looks at the disk itself) |
| an agent is at work, whatever the accounts say: others may share the one that is closed | "2 workers are on it.", or "The keeper is thinking." when it runs alone. After the owner stopped the keeper, "2 workers are on it. The keeper waits for you." |
| no account can start a session, and one is signed out | "Claude 1 is signed out. Enter signs in." |
| the same, and a vendor would bill extra usage | "Paid extra usage is on for Claude 1. Switch it off in its settings; I check again." |
| the same, and the accounts are closed | "Every account is used up until 14:20. I go on then." |
| the same, and the first to open rests after a session that failed | "The last session of Claude 1 failed: connection reset. I try again at 14:20." with the words of the tool: it is not used up (PROPOSED) |
| every open task names an account that only the owner can make usable | the sentence above on that account being signed out or billing extra usage, or "Claude 2 is not selected. Select it under Accounts, or tell me how to go on.", or "Claude 2 is not connected. Tell me how to go on." when it is gone |
| the owner stopped the keeper and has not written since | "I stopped thinking. Tell me how to go on." |
| nothing is left, and a version was given | "It is on branch hx/csv-export.", or "It is in the folder shop-csv-export. ..." |
| nothing is left | "No agent is at work. Tell me how to go on." A service may still run |
| else | what comes by itself |

PROPOSED: three sentences for the last row: "An instrument is at work." (while a call runs), "I go on at 07:10." (the keeper's time, or the next limit that ends) and "I go on in a moment."

`cargo run -p hx-tui --example alpha -- 80x24` prints all of them on made-up records.
