# Glossary

This file defines, in one line each, the terms of art used by the [founding issue](FOUNDING_ISSUE.md) and the specs. It elaborates the issue's "How to read this" and sections 5 to 14; the interface terms come from section 11 of the [evidence appendix](EVIDENCE.md). Where a term has a spec, that spec is authoritative.

## Identifiers that look alike

| Form | Means |
|---|---|
| D1 to D41 | a numbered decision of the founding issue, listed in [decisions.md](decisions.md) |
| D42 to D58 | a numbered decision of the any-goal amendment, listed in [decisions.md](decisions.md#any-goal-d42-to-d58) |
| D-01, D-02, ... | an item checked by `hx doctor`; not a decision |
| E0 to E8 | an experiment the harness runs on itself, in [experiments.md](experiments.md) |
| E, H, W | the three zones; zone E is the evaluator host, not an experiment |
| M0 to M5 | a milestone; M0-T01 is its first acceptance test |
| J-01 to J-12 | a test of a judge's own suite, in [11-goals-and-judges.md](spec/11-goals-and-judges.md#62-the-suite); not an acceptance test of a milestone |
| [M], [V], [R], [F], [C], [O] | evidence labels: measured by the source, vendor documentation or terms, user report, field notes, our calculation or simulation, our own choice |
| [MV], [DOC] | measured by a vendor or a platform about its own system; its published terms or documentation. Used from D42 on |

## Parts and places

| Term | Meaning |
|---|---|
| `hx` | placeholder name for the harness's own command |
| core | everything in this repository that knows no particular problem |
| bench | the part that builds, checks exactness, queues, times and stores raw trials; it contains the judge |
| judge | in specs 01 to 10: the pure function `judge(trials, plan) -> verdict`, with the job protocol around it. Since D45 that function is the **verdict rule**, and a judge is the locked arrangement of one goal (see [Goals and judges](#goals-and-judges)) |
| ledger | the only memory: append-only events, files by content hash, and a read-only view |
| `events.jsonl` | the append-only event log; with the blob store, the truth |
| blob store | files named by their SHA-256 |
| view | the SQLite database, rebuilt from the events on any mismatch |
| runner | picks the next question, compiles the brief, starts and stops legs, paces quota, makes every commit |
| scheduler | the program inside the runner that applies the ordered scheduling rules |
| watcher | mirrors the public list and trees, files lift questions, keeps copy and bar statistics |
| release (part) | owns classes, export filter, chance to pass, approval and submission; also called the release controller. From M5 it is also the actuator |
| supervisor | the one process in zone H that runs everything except the legs and is the only writer |
| adapter | the thin layer for one vendor tool, with the same seven operations for each |
| zone W | the worker OS user, where legs run, one clone each |
| zone H | the harness OS user, where the supervisor runs |
| zone E | the evaluator host, which holds pinned binaries, one lock and the protocol |
| file drop | a leg's only channel: requests in `outbox/`, answers in `inbox/` |
| `hx-eval` | the evaluator-side agent: a plain program in zone E that runs jobs and computes no verdict |
| `./ask` | the command a leg uses to write to the file drop; verbs `check`, `measure`, `runs`, `facts`, `note`, `done`; from M5 also `grade`, for grading sessions |
| `hx doctor` | the check of the three tools and their sign-ins, run at every start and after any version change; it blocks M1 |

## A goal started with `hx`

| Term | Meaning |
|---|---|
| window | what `hx` without an argument opens: one goal in the current project ([09](spec/09-owner-controls.md#14-the-window-of-hx)) |
| keeper | the one lasting agent of a goal: it talks with the owner, gives out tasks, builds instruments and hands over the result. Each of its sessions is new and starts from its notes |
| worker | an agent on one task, in a copy of a version |
| task | a piece of work that the keeper gives out, `t1`; it starts from a version |
| version | the files of a task as hx kept them, `t1.2`; `t0` is the start: the last commit of the project, or its files where there is no git |
| instrument | a folder with a name that the keeper or a worker built to help with the work: programs, a text, anything. It rules on nothing ([03](spec/03-pack-interface.md#132-instruments)) |
| set | one time that an instrument was put in use, or dropped, `o1`. hx keeps its files as they were then |
| call | one start of the program `run` of an instrument, `c1` |
| service | the program `serve` of an instrument in use, which hx keeps running |
| given | said of a version that the keeper handed over: a new branch, or a folder beside the project |
| page | an optional web page on this Mac that the keeper builds for the owner: the service of the instrument named `page` |
| account | one sign-in of a vendor's tool that hx may use; another meaning than the kind of question below |
| parent, engine | the two processes behind the window ([01](spec/01-architecture.md#45-the-processes-of-hx)) |

## The problem and its evaluator

| Term | Meaning |
|---|---|
| pack | everything specific to one problem: a `pack.toml` and the executables `build`, `check`, `run` and `official`; from M5 optionally `act` and `observe` |
| toy pack | the pack shipped here: a CPU program with synthetic noise and planted gains |
| card, evaluator | the one scarce, shared machine that takes the timings; in the first problem, a GPU |
| official evaluator, official machine | the contest's own machine, whose score counts; the card only predicts it |
| `evaluator_id` | the identity of the machine a job ran on; offsets and error bars are kept per evaluator |
| unit | one point of the first benchmark's score; 0.3 is about 0.02 % of it |
| bar | the official score that has to be beaten, read live |
| promotion step | how far above the bar a run must score to be promoted, read live |
| public list | the contest's list of submissions and results |
| standing counters | the counters a pack asks to run whenever a base is adopted |
| blind spot | an effect a pack lists as invisible or misread on this instrument |
| editable list, allow-list | the paths a leg may change; a commit outside it is refused |
| smallest useful gain | the smallest gain a pack says is worth keeping |

## Measuring

| Term | Meaning |
|---|---|
| job | one visit to the card, about seven minutes; the unit of evidence |
| trial | one timed run in a fresh process, inside a job |
| round | one interleaved pass over a job's arms; not the unit of evidence |
| arm | one of the builds timed in a job |
| base | the build a candidate is compared with |
| copy, null copy, null arm | a byte-identical copy of the base under another name, present in every job |
| null run, null race | a job or series that compares the base with its own copy |
| candidate | an exact build put forward for a verdict |
| ceiling arm, ceiling | a deliberately wrong-output build that removes a cost, to price it; it can never become a candidate |
| trace | an instrumented run used to learn, never entering a verdict |
| lead-in run | the uncounted first run of a job |
| palindromic order | the arms run in an order and then in reverse, so slow drift cancels |
| protocol version | the version of the job's rules; a new one starts a new null history |
| series | all jobs of one build against one base, on one evaluator, under one protocol version; a verdict belongs to a series |
| plan (of a verdict) | the numbers the judge uses for a series, fixed in advance and stored with every verdict |
| null history | one copy-minus-base value per job, kept per evaluator and protocol version; it gives the error bar |
| `priced`, `traced` | the answers to a ceiling and to a trace; neither is a verdict |
| look | a moment fixed in advance at which the judge may decide: after 2, 4 and 8 jobs |
| verdict | the judge's result, computed from trials and stored with its plan and protocol version |
| `accepted` | the mean is at least 2.0 standard errors above zero |
| `worse` | the mean is at least 2.0 standard errors below zero |
| `stopped` | at or below zero at an early look; frees the card and closes nothing |
| `level` | after 8 jobs, the interval excludes the smallest useful gain |
| `unresolved` | after 8 jobs, it does not |
| `rider` | an exact piece, not `worse`, that acts on a listed blind spot; carried in a release without credit |
| `continue` | the outcome in a file-drop reply when no look has decided yet; not a verdict |
| void | said of a job with a recorded fault; its trials enter no verdict |
| freeze | acceptances stop, with an alert, because the null history has drifted |
| foreign process | an unknown process on the device; it counts as busy and is never killed |
| panel, calibration panel | public trees with known official scores, timed on our card to learn the offset of each lineage |
| offset | the difference between the local reading and the official score, per lineage and evaluator, with its uncertainty |
| lineage | a family of code versions with a common ancestor |
| proxy | a cheaper stand-in for the card: a simulator, a counter, another GPU model; it never prices a small gain |
| backtest | a replay of stored trials through the judge |

## Work

| Term | Meaning |
|---|---|
| question | the unit of work: a kind, a pool, a target, a class and a card allowance |
| kind | `account`, `build`, `lift` or `combine`; a brief template in a text file. From M5 also `measure-design`, `judge-build` and `break` |
| account | a comparison of what the code must do with what stored trials show it does |
| lift | taking a published piece from a rival's tree |
| combine | measuring two patches or cards together |
| pool | a cost or resource that could be reduced, with its measured size |
| price | the measured size of a pool, with the resource removed, jobs and standard error; it expires with the base |
| capture ratio | the share of a ceiling that exact builds have kept, learned from the ledger |
| leg | one fresh agent session on one question |
| relay | a series of legs, each starting from the best code; one relay is the control in E2 |
| parked leg | a leg in state `waiting` for a job; it holds no provider slot and its clock stops |
| brief | the compiled text a leg starts from: question, numeric target, closed forms, up to one page of measured facts |
| `result.json` | what a leg hands in: an answer (`decisive`, `partial` or `blocked`), commit, evidence ids, cards, surprises, unfinished work |
| claim | a stored statement of kind `price`, `closure`, `fact`, `card` or `note`, with its origin; from M5 also `issue` |
| origin | how a claim is known: `measured`, `derived`, `read` or `guessed`; repetition never upgrades it. From M5 also `observed`, `graded` and `owner`, each written by one part only, and a verdict carries its origin too |
| closure | a claim that an exact form failed, with the base, the reason, its scope and what it depends on |
| reopen | a question filed because a new fact touched a closure's reason, or by the owner |
| card (claim) | a short note of a mechanism, its origin, the count behind it and the cheapest test that settles it; not the machine |
| embargo | the period in which a card stays hidden from sibling legs, until the judge has ruled |
| blind pair | two legs of different families on one question, neither seeing the other's work |
| piece | one separate, switchable improvement |
| stack | the confirmed private pieces, or provisionally kept ones, raced together against the base |
| champion | the best public tree plus our confirmed private stack |
| coarse regime, fine regime | effects above about ten times the noise; kept gains below about three times the noise |

## Families and quota

| Term | Meaning |
|---|---|
| family | a vendor's models: Claude, GPT or Gemini |
| provider | a vendor's plan as the runner paces it |
| window | a period over which a plan counts usage, with a reset time |
| reserve | the share of every window that pacing leaves unused (0.2 to start with) |
| burst | the small allowance above the pacing line (0.05 to start with) |
| throttle | a 429-like refusal with quota left; not a plan limit |
| paid overflow | a vendor's option to continue at paid rates past the plan's limit; it stays off |
| end class | how a session ended: `OK`, `QUOTA`, `THROTTLE`, `CONTEXT`, `AUTH`, `DENIED`, `REFUSED`, `HUNG`, `NO_ARTIFACT` or `ERROR` |
| quarantine | an adapter is not used until `hx doctor` passes |

## Privacy, release and the owner

| Term | Meaning |
|---|---|
| owner | the one human who holds the accounts and takes the decisions reserved to them |
| class | who may see a question, claim or candidate: `open`, `private` or `sealed` |
| `open` | any family; only the public source itself |
| `private` | families the owner has cleared; every measurement we make |
| `sealed` | only the family that found it |
| clearance | the owner's dated decision that a vendor may see `private` work |
| attestation | the owner's dated record that a training or overflow switch was checked |
| pass mark | the score a run must reach to be promoted: the bar plus the promotion step (PROPOSED in [08](spec/08-privacy-and-release.md#6-the-chance-to-pass)); the issue's formula writes `bar` for it |
| chance to pass | the probability that one official run reaches the pass mark |
| bad draw | an official run that reads far low; its share is `b` in the formula |
| `P_now`, `P_later`, `h` | the chance now; the chance after the work already queued; the chance per hour that the field passes the bar without our pieces |
| exclusive run | an official run of ours scored before any copy is scored |
| approval | the owner's consent to one tree hash, with an expiry and optionally a condition |
| redraw | another official run of an unchanged tree |
| canary | a planted string that must never appear in an export |
| lease | the owner's time-limited permission to start legs (`hx lease 24h`) |
| `STOP` file | a file with the effect of `hx stop` |
| heartbeat | a message at a fixed hour, whose absence is noticed from outside the supervisor |
| confirmed gain per card-hour | the harness's own score |

## Goals and judges

Amended by D42 to D58 (any-goal judges). These terms come from [11-goals-and-judges.md](spec/11-goals-and-judges.md), which is authoritative for them.

| Term | Meaning |
|---|---|
| goal | what the owner wants, stated in plain language; it has an id (`g1`) and a charter |
| charter | the owner's record of a goal: the statement and "done" in the owner's words, the horizon, the budgets, the actions allowed and forbidden, the limits |
| done rule | the operational form of "done": a metric, its origin, its rung and a number; written only when the owner adopts a plan |
| limit | a number that must not move, in the owner's words; each becomes a tripwire |
| measurement plan | a leg's proposal of how to measure progress on a charter: metrics by rung, stages, the kind of judge, the decision table, planted cases, known exploits, blind spots |
| verdict rule | the pure function `judge(trials, plan) -> verdict`; one for every goal, in the core |
| judge (since D45) | the locked arrangement that measures one goal: stages, job protocol, anchors, graders, constants; it has an id (`k1`), a kind and a version |
| kind (of judge) | `program`, `pairwise` or `blocks`: a job protocol, a reducer and an origin |
| reducer | the step that turns the trials of one job into the candidate's value and the null value: `arms` or `halves` |
| stage | one step of a judge: a `gate`, a `detector`, a `metric`, a `counter` or a `tripwire` |
| gate | a deterministic program that refuses an entry; `check` is the first gate |
| detector | a program or a graded check for one named fault |
| tripwire | a metric with a tolerance, judged against the level recorded at the lock; one tripped wire blocks `accepted` |
| working part | the part of a judge that legs can read and run |
| audit | the part of a judge that the bench holds and no leg reads; it answers `pass` or `fail` at promotion, and its uses are counted |
| lock, lock hash, `judge_lock` | the JSON object that names everything which can move a verdict; its SHA-256; that hash on every series and verdict |
| suite | the tests J-01 to J-12 that a judge passes before it may judge |
| anchor | something outside the agents that a judge is tested against: the owner's rating, a number from the world or the official side, or a planted case known by construction |
| anchor set | items of the same type as the entries, with the owner's ratings on pairs of them |
| `test`, `fit`, `retest`, `audit`, `fresh` pairs | owner-rated pairs: held back to test a judge; shown to judge builders; shown to the owner twice; held for the audit; rated later, near the champion |
| entry, item | what a leg submits under a `pairwise` judge; one of the parts it is split into |
| half-panel | one of the two independent groups of grading sessions that grade every pair of a job |
| grading session | a leg with the purpose `grade`: it grades a sheet of pairs and decides nothing |
| sheet | the pairs given to one grading session, with no author, arm or other vote |
| known pairs | the identical pair, the format-only pair and the fixed owner-rated pair in every `pairwise` job |
| trust | the state in which a graded judge still agrees with the owner on recent rated pairs and its known pairs have not drifted |
| working base, owner-confirmed | a base that graders and the audit confirmed; the same after the owner's blind check |
| rung | where a metric stands on the ladder: `outcome`, `leading` or `local` |
| relation | a fitted line from a metric to one of a higher rung, with its uncertainty; `unproven`, `proven` or `stale`. An offset is the relation with slope 1 |
| actuator | the release part, when it carries out actions in the world |
| action, payload | one thing done in the world; the exact bytes to be sent, approved by their hash |
| slot, block | one place for an action in time; the group of slots that makes one `blocks` job |
| mode `manual`, `interface` | the owner publishes a prepared payload by hand; the release program sends it through an official interface whose terms the owner has attested |
| observation | a number read from outside through an official interface or the owner's export |
| forbidden class | a class of action that the core never carries out and no charter can allow |
| approval canary | a planted item in a batch of approvals that a program stops whatever the answer |
| exploit | an entry that a draft judge accepts and that does not meet the charter; `open`, `guarded` or `declared` |
| judge issue | a claim of kind `issue`: a leg's report, with a failing example, that the judge misleads |
| honest exit | a leg's normal end with answer `blocked` and a judge issue |
| step user | the OS user under which judge stages written by legs run, without the network; it reads neither the ledger, nor the audit, nor a credential |

## Strategic partner and owner loop

Amended by D59 to D64 (strategic partner and owner loop). These terms come from [12-strategist-and-owner-loop.md](spec/12-strategist-and-owner-loop.md), which is authoritative for them.

| Term | Meaning |
|---|---|
| strategic tier | the owner and the optional strategist, sitting above the ledger and `hx`; decides what questions to pursue |
| execution tier | the supervisor, bench, runner, watcher, release and the legs; executes work, measures and enforces every invariant |
| strategist | one optional, persistent owner-side session per goal that reads the filtered ledger, presents discoveries to the owner, and proposes or files strategic questions |
| proposal | a staged control request (`ask`, `pin`, `drop`, `reopen`) from the strategist in `propose` mode, waiting for the owner (`hx proposal accept`) |
| briefing notebook (`strategist_note`) | the strategist's compacted, versioned summary stored as a blob; every number carries its ledger record ID |
| `strategist_share` | the share of a goal's quota budget reserved for automated strategist wake-ups (default 0.05) |
| unsteered lane | the reserved exploratory slot (D17 or one independent lineage) that the strategist cannot assign, reprioritise or drop |
| debrief (1-on-1) | a direct interactive conversation between the owner and a closed or parked leg (`hx leg debrief`), strictly one-way isolated so its transcript never reaches another leg |
| feed (`hx feed`) | a chronological read-only stream of leg outcomes, verdicts, unembargoed cards, surprises and proposals from the ledger |
