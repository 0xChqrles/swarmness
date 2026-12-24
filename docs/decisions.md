# Decisions

This file indexes every numbered decision of the [founding issue](FOUNDING_ISSUE.md) (D1 to D41, sections 5 to 11), then the contested points of its section 18 with the choice made. The issue holds the full wording and the reasons; where this table is shorter, the issue wins. Sources are in the [evidence appendix](EVIDENCE.md), sections 7 to 10.

Amended by D42 to D58 (any-goal judges). Decisions D42 to D58 were taken after the founding issue and are indexed in the [last section](#any-goal-d42-to-d58), each with what it extends or supersedes. The founding issue is a historical record and is not edited.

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
| 2026-12-24 | Any goal, and judges that legs build | D42 to D58, in the [section below](#any-goal-d42-to-d58) | the owner's request: state any goal in plain language, and let the swarm design and build the judge for it | extends goal 6 and D1, D2, D6, D8, D9, D11, D13 to D16, D18, D20 to D23, D26, D30, D37, D38, D40 and D41. Narrows three non-goals and adds three templates to a contested point; those four points wait for the owner's yes ([Q17](spec/open-questions.md#q17)) |

## Any goal (D42 to D58)

These decisions amend the founding design so that the harness takes any goal stated in plain language and the swarm builds the judge for it. They are specified in [11-goals-and-judges.md](spec/11-goals-and-judges.md), whose section 17 lists the sources cited here by number, and built in [M5](milestones/M5.md). None of them removes a founding decision: "Extends or supersedes" says what each touches.

**Strength** adds two marks to those above: [MV], measured by a vendor or a platform about its own system; and "pending", for what no source settles.

| Id | Decision | Extends or supersedes | Reason | Strength | Spec |
|---|---|---|---|---|---|
| D42 | Nothing starts without a goal charter recorded by the owner: the goal and "done" in the owner's words, the horizon, the budgets (quota, evaluator time, the owner's minutes, actions, money), the actions allowed and forbidden, the limits. The operational done rule is written only when the owner adopts a plan | extends goal 6 and D6 | a goal in plain language has no metric yet; ambiguous goals produced far more exploits | [O]; [M] (2511.21654) | [11](spec/11-goals-and-judges.md), section 3 |
| D43 | The judge is a deliverable, built before the work. Legs propose a measurement plan, blind, and build the judge; a program tests it; the owner adopts the plan and locks the judge. No agent decides | extends D1, D13 and D26. Narrows the non-goal "judge agents". Adds three templates to the four of the contested point "Kinds of work" | agents that wrote their own tests reported success on failing work; tests written after seeing faulty code catch fewer faults; delegated judgement of a specification drifted | [M] one preprint (2607.24300); [M] (2607.05139); [O] one project | [11](spec/11-goals-and-judges.md), sections 4 and 6.1; [05](spec/05-work-lifecycle.md), section 10 |
| D44 | No judge without an outside anchor: the owner's rating, a number from the world or the official side, or a planted case known by construction. A judge's quality is measured on anchors only; better work proves nothing about it. An audit needs one source that no leg wrote | extends D8 and D23 | a judge selected without anchors collapsed to "always pass", and trained work as well as a sound one | [MV] one family, three seeds (2607.12790) | [11](spec/11-goals-and-judges.md), sections 6.2 and 7.1 |
| D45 | One verdict rule, with its fixed words, for every goal. A kind of judge (`program`, `pairwise`, `blocks`) is a job protocol, a reducer and an origin. For `pairwise` the error has a floor from the number of distinct pairs | extends D20, D21 and D22, which become the protocol of kind `program` | ledger, scheduler and release stay as they are; a panel carries about two votes, and counting votes gives false significance | [O]; [M] (2605.29800, 2609.22512); the floor is [C] | [11](spec/11-goals-and-judges.md), section 5; [04](spec/04-measuring-service.md), section 17 |
| D46 | A judge passes its own suite before it judges: null, sensitivity, gates, degenerate entry, degenerate judge, invariance, known-good, contract, agreement, replay, gaming, cost. The gaming result is a bound, recorded with the attacker's family, model and allowance | generalises M0-T01 to M0-T05 | each test answers a measured failure of graded or agent-written judges | [M] several single studies. That a suite of this shape suffices: pending | [11](spec/11-goals-and-judges.md), section 6 |
| D47 | A judge has a working part that workers read and run, and an audit that no leg reads, that answers pass or fail at promotion only, and whose uses are counted. The lock is a content hash over everything that can move a verdict, grader models and versions included. A model change is a judge change | extends D2, D14 and the protocol-version rule | freezing agents' own tests barely helped, an outside audit did, and its numbers shown did harm; one model line went from 62 % to 10 % accepted on the same inputs | [M] one preprint, games (2607.24300); [M] one author (2611.20608). The safe number of audit uses: pending | [11](spec/11-goals-and-judges.md), sections 7.1 and 7.2 |
| D48 | Separation is by what a session can read and by family, not by leg. Graders are never of the entry's family; the attacker is never of the working part's families; a family that produced audit cases does not build while two others can; held cases are drawn by the harness. A session that wrote any part of a judge is never resumed to work under it | extends D2 and D26 | a leg is disposable; self-preference survives hidden names; read access drives exploits | [M] (2609.17857, 2611.18616, 2606.08960). Judges written and tested across families: no study found, pending E7 | [11](spec/11-goals-and-judges.md), section 7.3 |
| D49 | A leg may file a judge issue with a failing example and end; that end is a normal one. Only the owner upholds it. A new judge version starts a new null history and judges the champion again. New versions are planned for | extends D9, D15 and D16 | an exit of this kind cut cheating from 54 % to 9 % for one model; a judge that cannot change stops progress at its own ceiling | [M] (2510.20270), not for every model; [M] and [O], an essay with experiments | [11](spec/11-goals-and-judges.md), sections 7.4 and 7.5; [05](spec/05-work-lifecycle.md), section 10.4 |
| D50 | Origins are `measured`, `observed`, `graded` and `owner`, beside `derived`, `read` and `guessed`. Each is written by one part only. A claim and a verdict carry their origin, and a verdict its rung; the origin of a verdict follows from its judge's lock. A table says what each may create; `graded` and `observed` close no direction; the acceptance threshold is one for all | extends D8, which stands | filtering by type of source was the best defence against a repeated false claim; a grader can be fully consistent and half right | [M] (EVIDENCE.md, section 7.4); [M] (aacl-long.207) | [11](spec/11-goals-and-judges.md), section 8; [02](spec/02-data-model.md), section 12 |
| D51 | A model that grades is an instrument: blind, each entry alone and then the pair in both orders, a choice and no critique, its text never passed on. A graded judge is trusted only while it agrees with the owner on at least 30 held-out pairs and on fresh ones, beats the best trivial rule, and its known pairs do not drift. Without ratings it stops accepting. Owner-confirmed needs the owner's blind check | narrows the non-goal "model-judged tournaments in version 1"; extends D13: there is still no reviewer | the best ready-made judge was at chance on newly generated stories; plain pairwise is easily swayed | [M] (2507.00769, 2406.12319, 2504.14716). A graded judge under days of optimisation: no study found, pending | [11](spec/11-goals-and-judges.md), sections 9.1 to 9.4 |
| D52 | Variety is protected by the process: a blind first phase, a different lineage for each first leg, a champion per lineage, and no comparison across lineages by graders alone. Nothing is accepted for being different | extends D18, D23 and D26; narrows the non-goal "islands", for goals of taste only | collapse comes from interaction; assigned directions gave the best balance; the unusual is mostly not judged creative | [M] (2604.18005, 2605.30150, 2509.22641); the number of lineages is [O] | [11](spec/11-goals-and-judges.md), section 9.5 |
| D53 | A metric has a rung: `outcome`, `leading` or `local`. A relation between rungs, with its uncertainty, per lineage and evaluator, is fitted again at every observation, and predictions are stored before results. A relation is `unproven` until it has predicted, and `stale` by age, judge version or misses; in either state its metric leads to nothing outside the machine. A higher rung replaces a lower one | extends D23 and D11; D24 stands | the wrong offset was our most expensive error; an untested proxy scored below none; a surrogate can fail by too little to detect | [F]; [M] single runs; [M] one author (2609.30528) | [11](spec/11-goals-and-judges.md), section 10; [04](spec/04-measuring-service.md), section 17.5 |
| D54 | Every action in the world goes through the release program, which is the actuator. Limits that a program enforces come first: a closed list of types and of what they may do, the export filter, rates and totals, no repeated payload, tripwires, a stored prediction. The owner's approval of one payload hash comes second, batched, with a planted canary. Mode `manual` is the default. A pack gains the optional executables `act` and `observe`. The world is never a screen | extends D37, D38, D40 and D41 | people caught 13.6 % of planted dangerous commands and approve 93 % of prompts | [MV] a vendor promoting the alternative, on coding; the transfer to posts is an assumption | [11](spec/11-goals-and-judges.md), section 11; [08](spec/08-privacy-and-release.md), section 14; [03](spec/03-pack-interface.md), section 11 |
| D55 | The metric is never faked and the outcome never promised. The core holds forbidden classes that no charter can allow: bought or automated engagement, other accounts, impersonation, writing the metric, an interface whose terms the owner has not attested. An unexplained jump is left out and shown. No chance is printed from a forecast that has not itself been scored | extends D30 and the non-goal on account pooling | a faked number stops measuring the goal; the best models explain under half the variance of popularity | [O]; [M] (1602.01013) | [11](spec/11-goals-and-judges.md), sections 11.5 and 11.6 |
| D56 | Goodhart guards are structure: every limit of the charter is a tripwire fixed before the work; one tripped wire blocks, and no gain offsets it; a tolerance is judged against a fixed reference; promotion needs the audit; two audit failures in five promotions freeze acceptances | extends D14, D21 and D22 | instructions to be truthful did not prevent harm; tolerances were spent as a budget | [M] simulated audiences (2510.06105); [O] with counts | [11](spec/11-goals-and-judges.md), section 12 |
| D57 | From M0, `pack.toml` accepts `judge.kind`, every series and verdict carries the judge's lock hash, and every verdict its origin. M0 accepts only `program` and `measured`. Nothing else of the amendment lands before M5 | extends D6 and D8 | the log is append-only, and a change to the judge needs a replay of past verdicts, so a verdict must say which judge gave it | [O] | [11](spec/11-goals-and-judges.md), section 13.3; [M0](milestones/M0.md), task M0-12 |
| D58 | Judge stages that legs wrote run as a step user, without the network, that can read neither the ledger, nor the audit, nor a credential | settles, for M5, an OPEN of [01](spec/01-architecture.md), section 2 | such a stage would otherwise run beside the audit and the owner's ratings | [O] | [11](spec/11-goals-and-judges.md), section 7.3 |

What these decisions do not solve is section 15 of [11-goals-and-judges.md](spec/11-goals-and-judges.md). The owner's questions they raise are [Q13 to Q19](spec/open-questions.md#q13).
