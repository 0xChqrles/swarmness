# Milestones

This file is the roadmap: the five milestones with their gates, how `hx test mN` works, the order of the work and what can run in parallel. It elaborates section 14 of the [founding issue](../FOUNDING_ISSUE.md); the failure table and the doctor items come from sections 5 and 6 of the [evidence appendix](../EVIDENCE.md).

Amended by D42 to D58 (any-goal judges). A sixth milestone, [M5](M5.md), is not in the founding issue. It elaborates decisions D42 to D58. M0 to M4 keep their tests; one small task, M0-12, lands in M0 for it (D57).

Amended by D59 to D64 (strategic partner and owner loop). A seventh milestone, [M6](M6.md), elaborates decisions D59 to D64: the optional owner-side strategist, team feed, direct 1-on-1 debriefs and the unsteered exploratory lane. It is off by default and blocks nothing in M0 to M5.

## The five milestones

| | Goal | What it unlocks | Gate to the next |
|---|---|---|---|
| [M0. The instrument](M0.md) | a commit goes in, an honest verdict comes out; no agent is started | measuring from any terminal the same evening; honest error bars; a first chance to pass | M0-T01 to M0-T09 and M0-T11 pass; `hx doctor` has answered; M0-T10 may open M1 |
| [M1. One night](M1.md) | one Claude relay works 12 hours alone and loses nothing | unattended work; the relay that M4 compares the swarm with | M1-T01 to M1-T04 pass **before** the real night; then the night, M1-T05 |
| [M2. Three families](M2.md) | Codex and Antigravity join, blind to each other, inside their privacy classes | lifts within minutes of publication; takeover by another family; stacks that move with the base | M2-T01 to M2-T06, then the 48 hours of M2-T07 |
| [M3. Release](M3.md) | a release happens only at a computed chance, with the owner's approval of one tree | releasing without probing, leaking or repeating | M3-T01 to M3-T04 |
| [M4. Proof](M4.md) | the harness beats one restarting agent, or falls back to it | the default mode; a second problem | the experiments have reached their written end, and what did not pay is removed |
| [M5. Any goal](M5.md) | the owner states a goal in plain language, legs build its judge, and a program refuses a judge that fails its own tests | goals of taste and goals in the world; a first real goal of taste | M5-T01 to M5-T22; the owner's answer to Q17 |
| [M6. Strategic partner](M6.md) | an optional owner-side strategist above the ledger, team feed, 1-on-1 leg debriefs, and an unsteered lane | strategic co-piloting on open-ended goals without placing a manager in the execution loop | M6-T01 to M6-T10; the owner's answer to Q20 |

Only M0 has a budget: three days. Later milestones are ordered, not dated; M0 will show the pace. Until M3 the owner releases by hand with the existing scripts.

We can stop after M0 if it is enough. It is useful alone.

## How the tests run

`hx test mN` runs the acceptance tests of milestone N. Each test exits 0 or 1.

PROPOSED details:

- `hx test mN` prints one line per test, `<id> <result> <reason>`, and exits 0 only if every test passed. `hx test mN <id>` runs one.
- Results are `pass`, `fail` and `not run`. Not run (no card, no private data, no recorded night) counts as 1, with its reason.
- Tests on the toy pack run at every change. A test that needs the real card, a real plan or many hours never starts that run by itself: it checks the recorded run in the ledger, named by id.
- Simulated tests use a fixed seed and print it. Time in the failure tests comes from a clock the test controls, so 90 minutes of waiting pass in seconds.
- A task "makes a test pass" together with its dependencies. Where the injection or the replay comes in a later task, the id passes then.
- A test is never weakened to pass. A wrong test is a decision issue.
- `hx test m2` also reruns the toy tests of M0 and M1, and so on.

**Ids.** Tests are numbered per milestone in the order the founding issue lists them: M0-T01, M0-T02 and so on. Where one item of the issue holds several checks, letters separate them: M1-T02a, M1-T02b. Tasks are M0-01, M0-02; doctor groups M0-V1; doctor items D-01; owner's questions Q1; experiments E0. `D-01` is a doctor item, `D1` is a decision.

## Order of work

```text
M0-01 fixtures ─┐
M0-02 ledger ───┴─ M0 (instrument) ──┬── M1 (one night) ── M2 (three families) ──┬── M4 (proof)
                   hx doctor ────────┘                                           │
                   M0 (panel, hx chance) ─────────────────── M3 (release) ───────┘
```

1. M0-01 comes first, whatever else is decided: much of the record it saves sits in a temporary folder.
2. `hx doctor` runs beside M0 and blocks M1.
3. Nothing runs unattended on a real plan before the limit tests of M1 pass.
4. In M4, E1 comes before E2, because E2's control is the family that yields most in E1.
5. M5 follows M2 for judges and goals of taste, and M3 for the tasks that act in a simulated world. It does not wait for M4: its tests run on toy packs.
6. M6 follows M2 for `hx feed`, `hx leg debrief` and `program`-goal strategist runs, and M5 for open-ended taste/world goals. It blocks nothing before it.

## What can run in parallel

| While this runs | This can be built beside it | Why |
|---|---|---|
| the ledger, the toy pack and the judge (M0) | the ported timing script; `hx doctor` and its groups | no shared code beyond the record formats |
| null jobs on the card (M0) | everything on the toy pack | the card is the scarce part; keep it busy with M0-T01 |
| the runner and the failure table (M1) | M2-08 the watcher once M1-01 exists; M3-04 approval, M3-05 mock official server | they need only the ledger, the supervisor or a pack |
| the Codex adapter (M2) | the Antigravity adapter; the watcher | separate tools; the watcher starts no leg |
| the 48 hours of M2-T07 | M3-01 export filter, M3-02 more panel trees, M3-03, M3-06 | their dependencies are done; only M3-02 needs the card, in idle time |
| the experiments (M4) | M4-02 the second pack; M3, if it is not finished | neither needs the experiments' share of the card |
| M3 or M4 | lane A of M5 (charter, judges, taste) once M2's gate is passed; M5-04 and M5-13, the two toy packs, earlier still | they need no card: every test of M5 runs on toy packs with stub graders |
| M4 or M5 | M6-02 (`hx feed`) and M6-03 (`hx leg debrief`) once M2's gate is passed | read-only over the ledger and independent of judges/actuators |

PROPOSED: a task of a later milestone may start when its dependencies are done, as in this table. Gates are still passed in order.

## Issues

[issues.json](issues.json) holds one object per GitHub issue, in creation order: every task, every doctor group, every experiment and every question only the owner can answer. Its text is taken from the files in this folder and from [experiments.md](../experiments.md). If a task changes here, change its issue too. Links in it start at the root of the repository; whoever creates the issues may have to turn them into full addresses, since GitHub does not resolve them that way inside an issue. PROPOSED: doctor group M0-V8 carries the milestone M2, because it needs days of real legs.

Amended by D42 to D58 (any-goal judges). [issues-m5.json](issues-m5.json) holds, in the same shape, the issues that the any-goal amendment adds: the hook M0-12 (milestone M0), the owner's questions Q13 to Q19, the tasks M5-01 to M5-18 and the experiments E7 and E8. The same objects are at the end of `issues.json`, which stays the complete list.

Amended by D59 to D64 (strategic partner and owner loop). [issues-m6.json](issues-m6.json) holds the issues added by M6: the owner's questions Q20 to Q23, the tasks M6-01 to M6-08 and experiment E9. The same objects are appended to `issues.json`.

| Label | Used for |
|---|---|
| `milestone:M0` to `milestone:M6` | the milestone |
| `kind:task` | something to build |
| `kind:test` | a task that is mainly a test, a fixture set or a recorded run |
| `kind:verify` | an `hx doctor` group |
| `kind:experiment` | E0 to E9 |
| `kind:decision` | a question for the owner |
