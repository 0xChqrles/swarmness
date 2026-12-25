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
| [`hx pin`, `hx drop`, `hx ask`, `hx reopen`](#hx-pin-hx-drop-hx-ask-hx-reopen) | reorder, close, file or reopen a question | M1 |
| [`hx import`](#hx-import) | turn old notes into records | M1 |
| [`hx class`](#hx-class) | lower a class | M2 |
| [`hx approve`](#hx-approve) | approve one tree hash for release | M3 |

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
hx measure <commit> [--kind candidate|ceiling|trace] [--switch NAME] [--removes RESOURCE] [--blind-spot ID] [--wait]
```

| | |
|---|---|
| Does | what `./ask measure` does for a leg, for a commit the owner names: clean build, exactness check, then jobs in the queue |
| Reads | the commit in the harness's repository, the pack, the null history |
| Writes | through the bench: artifacts, jobs, trials, verdicts. From a terminal it belongs to no question |
| Output | at once: the job id and the commit. With `--wait`: each look as it comes (`continue`, with mean, standard error and jobs used), then the verdict |
| Exit | 0 queued, or with `--wait` a verdict was reached; 1 refused (reason `path`, `build`, `exactness`, `marked_ceiling`, `blind_spot`); 3 no answer in time |

- The default kind is `candidate`. `ceiling` needs `--removes` and marks the commit non-exact for ever (M0-T05).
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

### hx pin, hx drop, hx ask, hx reopen

```
hx pin <question> [--off]
hx drop <question> --reason TEXT
hx ask --kind account|build|lift|combine [--pool NAME] [--target NUMBER] [--class open|private] TEXT
hx reopen <question or closure> --reason TEXT
```

| Command | Does | Writes |
|---|---|---|
| `hx pin` | puts a question ahead of the ranking; `--off` returns it to the ranking | a question event |
| `hx drop` | closes a question, with the reason `owner` | a question event. **No closure claim**: an owner's drop says nothing about the idea (D9, D13) |
| `hx ask` | files a question, origin `owner`. It passes the same duplicate and closure check as any other | a question event, or a refusal naming the duplicate or the closure |
| `hx reopen` | reopens a closed question, or files a `build` question with the named closure attached | a question event; the closure keeps its text |

- Exit: 0 done; 1 refused (unknown id, duplicate, already in that state); 2 wrong command line.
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
| `hx goal show [<goal>]` | the statement, the horizon, the done rule and the distance to it, the budget lines used, the judge and its state, relations and their state. For a goal in the world it prints a chance only from a forecast that is `proven`; otherwise "no chance", with the reason | nothing |
| `hx goal amend <goal> <charter.toml>` | changes a charter. A change to done, actions, forbidden or limits supersedes the judge | `charter.changed` |
| `hx goal close <goal>` | ends a goal as `done`, `ended` or `stopped`. `done` is refused unless evidence of the origin and rung that the done rule names meets it | `charter.changed` |
| `hx judge list`, `hx judge show <judge>` | states, the suite's report, trust, audit uses, open exploits and issues | nothing |
| `hx judge adopt <plan>` | the owner accepts one plan as the meaning of the goal | `judge.changed`, `charter.changed` |
| `hx judge test <judge>` | runs the suite now | `judge.tested` |
| `hx judge lock <judge>` | exits 1 unless the state is `tested`. It shows the blind spots, the declared exploits and the audit's size by source, and refuses an audit with no source that no leg wrote | `judge.changed`; the pack's `judge.lock` |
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
| `plan_awaits_owner` | two valid plans exist and none is adopted |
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
| `hx service print --systemd\|--launchd` | prints ready-to-install Linux `systemd` or macOS `launchd` supervisor unit templates (D68) | nothing |
