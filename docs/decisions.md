# Decisions

This file indexes every numbered decision of the [founding issue](FOUNDING_ISSUE.md) (D1 to D41, sections 5 to 11), then the contested points of its section 18 with the choice made. The issue holds the full wording and the reasons; where this table is shorter, the issue wins. Sources are in the [evidence appendix](EVIDENCE.md), sections 7 to 10.

**Strength** is what the issue marks: [M] measured by the cited source, [V] vendor documentation or terms, [R] user report, [F] our field notes (three days, one team, one problem), [C] our calculation or simulation, [O] our own choice, to be tuned. "Unmarked" means the issue gives no label. `D1` is a decision; `D-01` is an `hx doctor` item.

## Architecture

| Id | Decision | Reason | Strength | Spec |
|---|---|---|---|---|
| D1 | One supervisor process, ordinary code, is the only writer; no model supervises and no agent holds a lock | model supervisors took over half the budget in one comparison, a live manager made teams 14 to 37 % worse, and agent-held locks cut 20 agents to the throughput of two or three | [M], two runs; [M]; a vendor's account | [01](spec/01-architecture.md) |
| D2 | Three zones, enforced by the operating system and not by prompts; legs run under a separate OS user, with a Linux virtual machine as fallback | prompted rules had no measured effect where structure did; our lanes deleted each other's binaries. It prevents accidents and is not a security boundary | [M], [F]. VERIFY (M0): D-03 | [01](spec/01-architecture.md) |
| D3 | A leg's only channel is a file drop, and the harness makes every commit | in one tool's sandbox, sockets were refused and commits failed, while writing a file worked | unmarked: our own check, no model call. VERIFY (M0): D-04 | [01](spec/01-architecture.md), [05](spec/05-work-lifecycle.md) |
| D4 | Jobs travel to the evaluator host; sign-ins never do | OpenAI warns against sharing one sign-in file across concurrent jobs or machines | [V] | [01](spec/01-architecture.md) |
| D5 | Each leg works in a local clone without remotes, not a linked worktree | linked worktrees share branch names, stashes and locks | [O]; a vendor's report | [01](spec/01-architecture.md) |
| D6 | The core knows no problem; a pack is a `pack.toml` and four executables, and a toy pack ships here | every test runs without a GPU, and nothing of the first benchmark can hide in the core | unmarked | [03](spec/03-pack-interface.md), [01](spec/01-architecture.md) |

## Data model

| Id | Decision | Reason | Strength | Spec |
|---|---|---|---|---|
| D7 | Any worker can be replaced from files alone, by any family | limits and crashes will end sessions; workers that could read all history and code ended 224 cycles worse | [V]; [M], one run | [02](spec/02-data-model.md) |
| D8 | A claim carries its origin, and only the bench writes `measured`; repetition never upgrades an origin | an uncontested false claim in shared memory was repeated in 97 to 99 % of probes; filtering by type of source was the best defence | [M] | [02](spec/02-data-model.md) |
| D9 | A closure names the exact form tested, the base, the reason and its scope; a new fact that touches the reason files a reopen | our largest later gain arrived this way, by our own notes, and we lost another without it | [F] | [02](spec/02-data-model.md), [05](spec/05-work-lifecycle.md) |
| D10 | Every trial is kept and can be queried without the card | the lead for one of our best late pieces sat in 44 stored trials | [F] | [02](spec/02-data-model.md) |
| D11 | Prices expire with the base and are measured again before they justify a new build | prices re-checked after a few base changes were out of date | [F] | [02](spec/02-data-model.md) |

## The life of a unit of work

| Id | Decision | Reason | Strength | Spec |
|---|---|---|---|---|
| D12 | Price first when the build is expensive (more than about an hour); a ceiling bounds only the resource its arm removed and never closes the idea | three lanes built expensive exact forms worth nothing; one closure on a ceiling reading was false | [F] | [05](spec/05-work-lifecycle.md) |
| D13 | A lead is dropped on a measurement, never on an opinion; there is no reviewer role | asking one older model to explain and fix raised its rejection of correct code from 26 % to 73 %, though a newer one barely moved; our own reviewers closed leads on paper | [M], [F]; evidence on the other side in the issue's section 2.3 | [05](spec/05-work-lifecycle.md) |
| D14 | Confirm stacks, not every small piece; a stack reading under half the sum of its parts is re-run with one piece removed at a time | four real gains of 0.3 confirm at the first look, one alone takes four to five jobs; pieces do not add | [C], [F] | [05](spec/05-work-lifecycle.md) |
| D15 | A leg ends at the first verdict that answers its question, or at a hard ceiling (90 minutes of agent time to start with); a waiting leg parks | stall rules never fired in 15 of 25 runs; our lanes ran hours past their answer | [M], [F]; the ceiling is [O] | [05](spec/05-work-lifecycle.md) |
| D16 | After three legs on one question and design without a kept gain, the next leg changes the design, the family or the question | the chance that the next leg improves the best fell from 61 % to 13 % after three failed legs | [M] | [05](spec/05-work-lifecycle.md) |
| D17 | One lane always works on the largest measured pool, with an aggressive numeric target and no method, judged after four legs | small pieces alone do not reach the bar; ideation without a measurement gave nothing; a polished design can hide a better one | [F], [M] | [05](spec/05-work-lifecycle.md) |
| D18 | The champion is the best public tree plus our confirmed private stack, kept as separate switchable patches | our base changed four times in about 22 hours, and one piece fell from 1.3 to 0.33 units across three bases | [F] | [05](spec/05-work-lifecycle.md) |
| D19 | A fact that three open questions rest on gets one independent probe before a fourth starts | one misread telemetry average fed many ideas; an origin of `measured` would not have caught it | [F] | [05](spec/05-work-lifecycle.md) |

## The measuring service

| Id | Decision | Reason | Strength | Spec |
|---|---|---|---|---|
| D20 | One job shape: base, byte-identical copy, one candidate, in palindromic order after a lead-in run; fresh, full-length, release-build processes of equal age; the mean is recorded, never the best run | each rule answers a false signal on our record | [F] | [04](spec/04-measuring-service.md) |
| D21 | The error bar comes from the running history of copy-minus-base, never from the spread inside one job; the copy never voids a job by itself; acceptances freeze when the last ten copies drift | our printed errors were several times too small | [F] | [04](spec/04-measuring-service.md) |
| D22 | The unit of evidence is the job, with looks fixed in advance after 2, 4 and 8 jobs; `accepted` from 2.0 standard errors above zero, `worse` from 2.0 below; only `level` and `worse` can support a closure | a rule fixed in advance keeps false accepts at about 5 %; selection is not evidence | [C], planning figures that M0 replaces | [04](spec/04-measuring-service.md) |
| D23 | A calibration panel of public trees with known official scores gives an offset per lineage and per evaluator; until then the card may not compare lineages or feed a release | the wrong offset was our most expensive error | [F] | [04](spec/04-measuring-service.md) |
| D24 | Cheap proxies may find questions and prove exactness, never price a small gain; a counter that does not move as predicted never blocks a measurement | the closest published proxy method ignores differences under 1 %, and our gains are about forty times smaller; one real gain had the wrong stated mechanism | a cited study, unmarked in the issue ([M], single runs, in EVIDENCE.md); [F] | [04](spec/04-measuring-service.md) |
| D25 | Every job carries an `evaluator_id`; the owner decides in advance whether a rented card of the same model may be used, with a spending limit | our card vanished for an evening at the decisive moment | [F]; rivals' own claims | [04](spec/04-measuring-service.md) |

## Three model families

| Id | Decision | Reason | Strength | Spec |
|---|---|---|---|---|
| D26 | Apart first, then cards, then combine; the machine settles disagreements | variety collapsed one round after families read each other's solutions; two wrong models agreed 60 % of the time on one dataset; combination was our largest source of gain after the first day | [M], [M], [F]. Mixing is a bet that E4 tests | [05](spec/05-work-lifecycle.md) |
| D27 | Roles follow quota and privacy first, then measured yield; start with one leg, then one per family with at most two allowed to request the card | quota feeds 3 to 6 workers and the card under two verdicts an hour; no role is fixed by reputation | [C]; [M], n = 4; thresholds [O] | [05](spec/05-work-lifecycle.md) |
| D28 | Briefs are compiled by a program: a question and a numeric target, no method, the closed or claimed forms, at most one page of measured facts, every number with its record id | a numeric target was worth about as much as the reset; forbidding the dominant approach worked where "be creative" did nothing; our briefs that asked for an account produced | [M], small n; [M]; [F]. The fact page is tested by E3 | [05](spec/05-work-lifecycle.md) |
| D29 | Who is working on what is visible to every leg; what they found is not, until a verdict | without peer status two agents were slower than one | [M] | [05](spec/05-work-lifecycle.md) |

## Quota and tools

| Id | Decision | Reason | Strength | Spec |
|---|---|---|---|---|
| D30 | Spawn the official, unmodified binary directly, with an allow-listed environment and explicit permission flags; refuse to start if money could be spent; never `claude --bare` | an API-key variable silently bills an API account, and `--bare` cannot use the plan | [V] | [06](spec/06-adapters.md) |
| D31 | An exit code or a "success" field is never proof of work; a leg counts only if its `result.json` validates and its commit exists | a rate-limited Claude run can report `subtype: "success"`, and `agy` exits 0 after a denied tool call | [V] | [06](spec/06-adapters.md) |
| D32 | Pace against every window: `used(t) <= (1 - q) * (t - s) / (r - s) + b`, with `q` = 0.2 and `b` = 0.05; the first ten legs of a kind also carry a cap in quota points | one burst can exhaust a week; no plan size is published | [V]; `q` and `b` are [O] | [07](spec/07-quota.md) |
| D33 | The harness owns the wait, and classifies a failure before retrying | all three vendors return 429-like errors that are not quota; headless workflows fail instead of pausing; a sleeping session holds a claim and a stale context | [V, R], [V], [O] | [07](spec/07-quota.md), [06](spec/06-adapters.md) |
| D34 | Pin tool versions, run `hx doctor` at every start and after any version change, and cap each tool's own fan-out | all three vendors changed plans or limits this autumn; parallel agents multiply quota use | [V] | [06](spec/06-adapters.md) |

## Privacy and release

| Id | Decision | Reason | Strength | Spec |
|---|---|---|---|---|
| D35 | Every measurement we make is `private`, including measurements of public trees | every timing of a public tree that we printed in a note was an insight handed over | [F] | [08](spec/08-privacy-and-release.md) |
| D36 | Google starts as `open` only | its terms ask users not to submit confidential information, and no official text found says that the setting, once off, means no training | [V] | [08](spec/08-privacy-and-release.md) |
| D37 | Only the release program holds submission and push credentials; it exports from an allow-list and fails closed | our largest leak was our own public notes | [F] | [08](spec/08-privacy-and-release.md) |
| D38 | The official evaluator is never a screen for private work | screening there published each piece as it was tried | [F] | [08](spec/08-privacy-and-release.md) |
| D39 | Recommend a release when `P_now` is at least 80 %, or at least 50 % and above `P_later x (1 - h)^hours`; never below 50 % | at about one chance in nine we gave the field a piece that the winning tree then carried; waiting is not free either | [F], [C]. One release; both thresholds are starting values | [08](spec/08-privacy-and-release.md) |
| D40 | The owner approves one tree hash, with an expiry and optionally a condition; a standing rule exists and is off by default | it keeps the night window without dropping the decision (EVIDENCE.md, section 10) | unmarked | [08](spec/08-privacy-and-release.md), [09](spec/09-owner-controls.md) |
| D41 | A release needs a staged second run, a prepared port of the remaining private pieces, and the owner or an armed approval available for the next two hours | we once published a new piece and then lost the network for hours while the field built on it | [F] | [08](spec/08-privacy-and-release.md) |

## Contested points and the choice made

Three designs and three critiques preceded the issue. The reasons are in EVIDENCE.md, section 10. Do not reopen one of these without new evidence.

| Point | Choice | Decision |
|---|---|---|
| First milestone | the instrument alone, with a first panel; not a relay, not tool checks first | [M0](milestones/M0.md) |
| Statistics | jobs, not rounds; plan with a per-job error of 0.25 and measure it; the copy sets the error bar and never voids a job | D21, D22 |
| Pricing | a default for long builds, not a gate; a low ceiling closes only what its arm removed | D12 |
| A level reading on a known blind spot | a `rider`: carried in a release, no credit | D22 |
| A predicted counter that did not move | recorded, never blocks | D24 |
| Agent channel | file drop, harness commits, local clones | D3, D5 |
| Worker zone | a separate OS user, with a virtual machine as fallback | D2 |
| Codex | `exec` for legs and the app-server for quota; the evidence is silent, so the simpler one | [open question 6](spec/open-questions.md#q6) |
| Fleet | one leg, then one per family with two card lanes; two builders per question, every free leg from a ceiling of 3 units | D27 |
| Kinds of work | four templates (`account`, `build`, `lift`, `combine`), not seven | [05](spec/05-work-lifecycle.md) |
| Queue order | lifts before ceiling arms, since a lift loses value by the minute | [04](spec/04-measuring-service.md) |
| Exchange between families | cards embargoed until the verdict, the board visible, Gemini on public trees only | D26, D29, D36 |
| Release | a chance with a bad-draw term; 80 %, or 50 % when waiting is computed to be worse; the owner approves one tree hash, and a standing rule is off by default | D39, D40 |
| Unattended limit | lease and stop file | [09](spec/09-owner-controls.md) |
| Pacing | the per-window formula, plus a per-leg cap at first | D32 |
| Control experiment | two of three 24-hour blocks, none lost, a tie goes to the relay, after the family trial | [E2](experiments.md) |
| Test problems | the toy pack now, a simulator pack in M4 | D6 |
| Dates | only M0 has a budget | [milestones](milestones/README.md) |

## Decisions taken since the founding issue

Add a row when the owner settles an [open question](spec/open-questions.md) or changes a decision, and when the builder makes a choice the issue left open.

| Date | Subject | Choice | Reason | Changes |
|---|---|---|---|---|
| | Implementation language | OPEN: the builder's choice, made once in M0 | | |
