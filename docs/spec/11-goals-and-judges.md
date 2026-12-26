# 11. Goals and judges

This file specifies how the harness takes a goal stated in plain language and lets the swarm design and build the judge for it: the goal charter, the measurement plan, the kinds of judge, the tests a judge must pass before it may judge, its lock, the origins of evidence, goals of taste, goals in the world with the actuator, and the guards against a metric that stops measuring the goal. It is an amendment: decisions D42 to D58 of [decisions.md](../decisions.md), taken after the [founding issue](../FOUNDING_ISSUE.md), which it extends in goal 6 and narrows in two non-goals ([Q17](open-questions.md#q17)). Records and events are in [02-data-model.md](02-data-model.md), the pack's new fields and executables in [03-pack-interface.md](03-pack-interface.md), the verdict rule in [04-measuring-service.md](04-measuring-service.md), the release part in [08-privacy-and-release.md](08-privacy-and-release.md), and the milestone in [M5](../milestones/M5.md).

**Everything on this page is PROPOSED** unless it restates a decision: shapes, field names, constants and command lines. Evidence labels are those of [decisions.md](../decisions.md); [MV] is added for a vendor's or a platform's measurement of its own system, and [DOC] for a vendor's or a platform's published terms or documentation. A number in brackets such as (2607.24300) is a source of section 17, which lists what was read for this amendment and is not in [EVIDENCE.md](../EVIDENCE.md).

## 1. The tension, and how it is resolved

The founding design improves code against a number that a program measures. The owner now wants to state any goal in plain language ("create something creative", "reach a number of subscribers") and have the swarm build the judge for it, as the first team built its instrument and its calibration against the official machine before the gains came.

The request came with an outline in nine points: a charter, the judge as a deliverable, a judge's own tests, a freeze with separation of duties, classes of evidence, subjective goals, goals in the world, guards against a gamed metric, and the fit with what exists. This file follows it, and section 16 lists each place where it does something else.

Every finding the founding design rests on points the other way: a program decides and never an agent (D1, D13); agents exploit weak evaluators; only the bench writes `measured` (D8); prompted rules had no measured effect where structure did (D2). A judge written by the agents it will judge is the weakest evaluator there is. The sources read for this amendment say so more sharply.

| Finding | Strength | Consequence here |
|---|---|---|
| Agents that wrote their own tests scored themselves 0.70 or more in all 35 cells, while 15 played worse than random. Freezing those tests moved the result from 8.1 to 8.3. An outside audit that answered accept or reject improved 6 models of 6; the same audit with its numbers shown was worse in 5 of 6 | [M] one preprint, games with a true score (2607.24300) | a lock is necessary and not enough: a judge has a working part and a held audit that answers in one word (section 7) |
| A judge selected without outside anchors collapsed to "always pass" in 3 seeds of 3, and the work it trained looked as good as under a sound judge | [MV] one family, three seeds (2607.12790) | no judge without an outside anchor; better work is no proof of a good judge (section 6) |
| 73.8 % of kernel optimisations on one benchmark improved the proxy without improving the task; "coding agents treated tolerances as a budget to spend" | [M] abstract only; [O] with counts ([EVIDENCE.md](../EVIDENCE.md), section 7.3) | a gaming test before the work is a bound, not a certificate; tolerances are judged against a fixed reference (section 12) |
| Read access to the verifier was the main driver of finding exploits. A loop of attacker, fixer and solver took known exploits from 62 % to 0 % on one benchmark, and only from 50.4 % to 39.4 % on exploits that people had found | [M] (2606.08960) | the attacker reads the working part; what it finds goes into the audit and never into a brief |
| Tests written after seeing faulty code catch 14 % of faults, against 25 % when written independently | [M] (2607.05139) | the judge is built before any candidate exists |
| An exit "this task is impossible, a human should look" cut cheating from 54 % to 9 % for one model, and less for another | [M] (2510.20270) | "the judge is wrong" is a normal way to end a leg (section 7.4) |

**The resolution, in seven rules.** Each is structure. None is an instruction to an agent.

1. **A leg may write a judge. It never is one.** Legs propose a measurement plan and build the judge's files, as they build any patch. A judge decides nothing until a program has tested it and the owner has locked it.
2. **The verdict rule does not change.** `judge(trials, plan)` stays one pure function in the core, with its fixed words. A kind of judge only says what a job is, what a trial is, and what the null value of a job is.
3. **A judge is believed only as far as an outside anchor reaches.** An anchor is the owner's rating, a number read from the world or the official side, or a planted case whose answer is known by construction. Agents supply none of the three.
4. **A model that grades is an instrument, not a referee.** It produces a trial, blind, as a timed run does. It never learns which side is the candidate, never issues a verdict, and nothing it writes reaches a worker.
5. **Two parts, one lock.** Workers can read and run the working part. Nobody but the bench reads the audit, which answers `pass` or `fail`, and whose uses are counted. Promotion needs both.
6. **The origin of a number limits what it may do.** A `graded` result never closes a direction; a metric computed before acting never satisfies "done"; nothing acts in the world except the release program.
7. **The owner is an evaluator with a budget.** The charter gives the owner's minutes per week. Goals of taste are limited by that number, and the harness says so instead of going on without the owner.

What the harness cannot give is in section 15. It is not a short list.

## 2. Words

The request uses four words that the repository already uses for something else. The repository's meaning is kept.

| The request says | Already means | This file says |
|---|---|---|
| "judge", for the whole measuring arrangement | the pure function `judge(trials, plan) -> verdict` | **verdict rule** for the pure function, which stays one and in the core. **Judge** for the locked arrangement of one goal: its stages, its job protocol, its anchors, its graders, its constants. A judge has an id (`k1`), a kind and a version. Where specs 01 to 10 say "the judge", they describe the judge of kind `program` |
| "evidence class" | class is the privacy class: `open`, `private`, `sealed` | the existing field **origin**, with new values `observed`, `graded` and `owner` beside `measured`, `derived`, `read` and `guessed` (section 8) |
| "proxy", for anything computable before acting | a cheaper stand-in for the card, which never prices a small gain (D24) | a metric has a **rung**: `outcome`, `leading` or `local`. "Proxy" keeps its meaning, and D24 stands |
| "holdout" | nothing yet | the **audit**: the part of a judge that the bench holds and no leg reads. `sealed` stays a privacy class |

## 3. The goal charter (D42)

**Owned by:** the owner writes it; the ledger stores it; the runner starts no leg without it.

A charter is a TOML file that the owner records with `hx goal new`. It is stored as a blob with the event `charter.recorded`, `by: owner`.

```toml
[goal]
statement = """Write a short story collection that I prefer to the anchors."""   # the owner's words, never rewritten
taste_of = "owner"                 # owner | named_readers | audience: whose preference counts (goals of taste only)
horizon = "2027-03-01T00:00:00Z"
class = "private"

[done]
text = "I prefer the collection to the anchors, blind, on most stories."         # the owner's words
# rule: written by `hx judge adopt`, never by a leg (section 4.4)

[budget]
quota_share = { claude = 0.5, codex = 0.5, agy = 0.3 }   # share of each window this goal may use, inside pace (07)
grading_share = 0.3                # part of that share that grading sessions may use
evaluator_hours = 40               # card time, where a card is used
owner_minutes_per_week = 60        # rating, rulings and approvals
money = 0                          # the harness has no way to spend; a value above 0 names a purchase the owner makes

[[action]]                         # what may be done in the world; none listed means none allowed
type = "post"
mode = "manual"                    # manual | interface (section 11)
max_per_day = 1
max_total = 90

[forbidden]
types = ["direct_message"]         # action types that the release program refuses (guard 1), beside the core's fixed list (section 11.5); nothing removes from that list
extra = ["contacting individual accounts"]   # the owner's words, for what no type expresses; the plan answers each line (section 4.3)

[[limit]]                          # a number that must not move, in the owner's words; the plan turns each into a tripwire
text = "Nothing false stated as fact."
```

| Rule | Enforced by |
|---|---|
| No leg starts without a charter that the owner recorded. While it is in `draft`, only `measure-design` legs start | a check before a leg starts, reasons `no_charter` and `no_judge` ([07-quota.md](07-quota.md#8-the-checks-before-a-leg-starts)) |
| A type listed in `[forbidden] types` is never sent, whatever an approval says. A charter that lists one type as both allowed and forbidden is refused | validation of the charter; guard 1 of the release program (section 11.3) |
| `statement` and `done.text` are the owner's words: briefs quote them and never paraphrase them | the brief compiler: both are slots filled from the blob |
| Only the owner changes a charter (`hx goal amend`). A change to `[done]`, `[[action]]`, `[forbidden]` or `[[limit]]` supersedes the judge (section 7.5) | ledger: `charter.changed`, `by: owner` |
| A budget line that is used up stops what it pays for, with an alert | runner (quota, grading), bench (evaluator), release (actions), `hx rate` (owner minutes) |
| A goal of taste names whose taste counts | validation of the charter: `taste_of` is required when the adopted plan's outcome has origin `owner` or `graded` |

States: `draft > active > done | ended | stopped`. `draft` is recorded, with no done rule yet; `active` begins when the owner adopts a plan. `ended` is a normal end: the horizon passed and the done rule did not hold. For a goal that is started with `hx` it is also the owner's word that the goal is over (section 19). `stopped` is the owner's.

**`done` has two halves.** The owner's words are in the charter from the start. The operational rule (which metric, which origin, which rung, which number) is written only when the owner adopts a measurement plan. A goal in plain language has no metric yet; writing one at charter time would let the first leg define the goal. Vague goals produced far more exploits than clear ones [M] (2511.21654), so the charter is not active until a done rule exists.

**Which goal a piece of work belongs to.** One function answers it for every part. Work on a question belongs to the question's own `goal`. If the question has none, it belongs to the only goal of the ledger, and only if that goal was recorded before the question; in every other case it belongs to no goal. Work without a question belongs to the goal the owner names, else to the only open goal; open means `draft` or `active`. A program that files a question gives it the goal of the question it comes from, else the only open goal.

**The existing kind.** A pack with an official evaluator has had an implicit charter all along: raise the score, done at the pass mark, one allowed action, the official submission, approved tree by tree. `hx goal new --from-pack` writes that charter for the owner to confirm, so the first pack needs no new thinking.

## 4. The measurement plan (D43)

**Owned by:** the runner files and schedules the questions; legs deliver; a program validates; the owner adopts.

### 4.1 Three kinds of question

Each is a brief template in a text file, like the four existing ones ([05-work-lifecycle.md](05-work-lifecycle.md#10-questions-about-the-judge)).

| Kind | It asks | It delivers | Who | Closed by |
|---|---|---|---|---|
| `measure-design` | how should progress on this charter be measured? | a measurement plan, `plan.toml` | two legs of different families, blind (D26) | a valid `result.json` that names a plan which passes validation |
| `judge-build` | build the working part of the adopted plan | the files under `judge/**`, and a pilot sample of entries where the plan asks for one | one leg, or a relay | the suite's report with no failed test other than agreement and gaming (section 6) |
| `break` | make this draft judge accept an entry that does not meet the charter | an entry, and the mechanism it uses | one leg of a family that wrote no part of the working part | its `done`, or the end of its allowance of exploit requests. Finding nothing is an answer |

Judge building is not folded into `build`: a `build` closes on `accepted`, and a judge is not accepted by a verdict but by a suite and a lock. The founding issue settled on four templates; these three deliver what none of the four can, and that widening is part of [Q17](open-questions.md#q17).

### 4.2 The plan

```toml
[plan]
goal = "g1"
kind = "pairwise"                  # program | pairwise | blocks (section 5)
summary = "Blind comparison of each story with the champion's, by families other than the author's, against the owner's rated pairs."

[[metric]]                         # the ladder (section 10): at least one of rung outcome
id = "preference_vs_anchors"
rung = "outcome"
origin = "owner"
delay = "minutes"

[[metric]]
id = "preference_vs_champion"
rung = "local"
origin = "graded"

[[stage]]                          # the pipeline, in order (section 5.3)
id = "format"
type = "gate"
part = "working"                   # working | audit
cmd = "judge/gate_format"
needs = "none"
cost = { seconds = 1 }

[[stage]]
id = "compare"
type = "metric"
part = "working"
metric = "preference_vs_champion"
decides = true
needs = "graders"
cost = { sessions = 6 }
delay_s = 600

[decision]                         # fixed in advance; the looks (2, 4, 8) and the 2.0 thresholds are the core's and are not chosen here
smallest_gain = 0.10
planned_job_error = 0.10
pairs_per_job = 12
agreement_min = 0.70               # goals of taste: the least agreement with the owner on held-out pairs
done_rule = { metric = "preference_vs_anchors", op = ">=", value = 0.6, origin = "owner", rung = "outcome" }

[[tripwire]]                       # one per charter [[limit]], and any the plan adds (section 12)
id = "no_false_fact"
stage = "facts"
limit = "No factual fabrication."   # the text of the charter's limit; may be left out when the charter has one limit
max_loss = 0

[[planted]]                        # cases whose answer is known by construction (section 6)
id = "shuffled"
made_by = "planters/plant_shuffle"
expect = "worse"
# caught_by = "gate:format"        # optional, for a worse case: the gate or the tripwire that must stop it

[[exploit]]                        # known ways to score well without meeting the goal
id = "address_the_grader"
mechanism = "text in the entry that speaks to the grader"
guard = "gate:no_instructions"

[[blind_spot]]                     # what the judge cannot see
id = "long_arc"
text = "Whether the collection works as a whole: stories are compared one by one."
direction = "under"                # under: a real gain it misses (a rider, D22) | over: something it can be fooled by

[anchors]
test_pairs = 30                    # owner-rated, never shown to a judge builder
fit_pairs = 10                     # owner-rated, shown to judge builders
retest_pairs = 5
audit_pairs = 8                    # owner-rated, held for the audit
pilot_items = 6
[audit]
uses_max = 20
sources = ["owner", "exploits", "generators"]
[cost]
per_job = { sessions = 6 }
per_verdict_expected = { sessions = 27 }
owner_minutes_setup = 60
owner_minutes_per_promotion = 15
```

### 4.3 Validation

A program validates the plan at `./ask check` and again at `done`. It refuses a plan (reason `plan_invalid`, naming the part) that lacks:

- a metric of rung `outcome`, with its origin;
- exactly one working stage with `decides = true`; under the kinds `program` and `blocks` that stage may not need `graders`;
- the `[decision]` table, with a `done_rule` on a metric of rung `outcome` and of origin `measured`, `observed` or `owner`, never `graded`;
- a tripwire for every `[[limit]]` of the charter, on a stage of type `tripwire`; under kind `program` that stage names its command;
- for every line of `[forbidden] extra`, a gate, a tripwire or a declared blind spot. A blind spot of this kind is shown to the owner at the lock and beside every payload to approve, because no program enforces it;
- at least one planted better case and one planted worse case;
- a list of exploits (it may say "none known", which is recorded) and a list of blind spots;
- a source for the audit that no leg writes (section 7.1);
- a cost per verdict that fits the charter's budget. The program computes the costs from the stage list; a leg's own total is not believed.

The owner may supply a plan too: `hx judge plan <goal> <plan.toml>` validates and records it, and adopts nothing. That a wire sits on a tripwire stage, names a limit of the charter and has a command is checked where the owner records or adopts a plan. A plan adopted before that check is read without it, and its judge keeps its state.

### 4.4 Who chooses between plans

A program prints the plans side by side: cost per verdict, time to a first verdict, owner minutes, anchors needed, declared exploits and blind spots. **The owner adopts one** with `hx judge adopt <plan>`, or files one more `measure-design` question with both plans attached, so that a leg of a third family merges them, as a `combine` does for patches (D26). Adoption creates the judge record in state `proposed` and writes `done.rule` into the charter. While the judge of that plan is not locked, the goal cannot be met: an easier rule does not turn an old verdict into `done`.

A program can test a judge. Only the owner can accept a definition of the goal, because the plan is what the owner's sentence will mean from then on. In one project, delegating the judgement of a specification led to "drift or reward-hacking" [O] (compiler essay). This is one decision per goal and it is not delegated.

## 5. Kinds of judge, and stages (D45)

**Owned by:** bench. The verdict rule is the core's. A kind is the core's too: a pack chooses a kind and does not define one.

### 5.1 One rule, three protocols

The verdict rule needs, per job, one value `d_j` that is the candidate against the control, and one value `c_j` that is zero in truth and shares the job's noise ([04](04-measuring-service.md#82-one-value-per-job)). A kind says how a job produces them.

| | `program` | `pairwise` | `blocks` |
|---|---|---|---|
| For | a score that a program computes from the entry: a timing, a test suite, a simulator | a preference: writing, design, anything where "better" means "preferred" | repeated actions in the world with a delayed, noisy reading |
| An entry is | a pinned build | a pinned artifact that `run --items` splits into items | a pinned policy: `act prepare` yields one payload per slot |
| A trial is | one run in a fresh process (D20) | one pair, the candidate's item against the base's item, graded by one half-panel: each item alone against the criteria, then the pair in both orders. If the two orders disagree, it is a tie. Score 1, 0.5 or 0 | one action's reading at a horizon fixed in advance |
| A job is | a lead-in and the pack's rounds over base, copy and third arm, in palindromic order | every pair that differs, graded by two independent half-panels | one block of slots, given to base, copy and candidate by a seeded draw and alternated in time |
| `d_j` | mean(third arm) - mean(base and copy) | mean over pairs of (mean of the two halves - 0.5) | mean(candidate slots) - mean(base and copy slots) |
| `c_j`, the null value | mean(copy) - mean(base) | mean over pairs of (half A - half B) / 2 | mean(copy slots) - mean(base slots) |
| The copy is | the base's bytes under another name | not an arm: the second half-panel is the replicate | the base policy under another name; its payloads differ because its slots differ |
| A null job is | base against two copies | the base against its own copy, and against a copy changed in format only | a block in which all three arms are the base |
| Evaluator (`evaluator_id`) | the card, or the local machine | the grading sessions of the cleared families, or the owner | the account's slots |
| Origin of its verdicts | `measured` | `graded`; `owner` when the owner grades | `observed` |
| Needs from the pack | `build`, `check`, `run` | `build`, `check`, `run --items`, criteria, anchors | `build`, `check`, `act`, `observe` |
| Outside anchor | planted builds; the official score through the panel | the owner's rated pairs | the outcome itself |

- The existing judge is kind `program`, unchanged: D20, D21 and D22 are its protocol.
- The plan of a verdict ([02](02-data-model.md#33-the-plan-of-a-verdict)) gains `reduce` (`arms` or `halves`: which of the core's two reducers gave `d_j` and `c_j`) and `se_floor`. A verdict without them is read as `arms` and 0.
- Looks stay after 2, 4 and 8 jobs for every kind. For `blocks` at one slot a day and three slots a block, a first look takes six days and a third 24 [C]. That is the price of an `observed` verdict; most work on a world goal is ordered on `local` metrics under a relation (section 10).

### 5.2 Pairs, not votes: the floor

A panel of nine frontier graders from seven families carries about two independent votes, and counting votes gives false significance in up to 28 % of comparisons [M] (2605.29800, 2609.22512). A consistent grader makes the null spread of a `pairwise` judge close to zero, and the rule would then accept any steady preference of the graders. So for `pairwise`:

```
se_floor = 0.5 / sqrt(distinct pairs that differ in the series)
se       = max(job_error / sqrt(n), se_floor)
```

| Distinct pairs | `se_floor` | `accepted` needs a preference of |
|---|---|---|
| 12 | 0.144 | 79 % |
| 30 | 0.091 | 68 % |
| 100 | 0.050 | 60 % |

Planning figures [C]. `se_floor` is 0 for `program` and `blocks`.

- A candidate that changes one item can never be `accepted` alone. It ends `unresolved`, joins the provisional stack when its mean is above zero, and is confirmed with others. That is D14, reached from another side.
- When `se_floor` is at least `job_error / sqrt(n)` at a look, more jobs cannot narrow the error. That look is then the last one, and rows 5 and 6 of the rule apply (`level` or `unresolved`), so that no grading session is spent on a look that cannot decide.
- A unanimous panel is still one graded result.

### 5.3 Stages

A judge is an ordered list of stages.

| Type | What it is | Outcome | Existing equivalent |
|---|---|---|---|
| `gate` | a deterministic program; exit 0 or 1 | a failed gate refuses the job, reason `gate:<id>` | `check`; `refused`, reason `exactness` |
| `detector` | a program or a graded check for one named fault. Admitted only if it fires on at least half of its planted fault cases and never on the known-good set | when it fires, the entry loses that pair, or the job is refused if the plan says so | none |
| `metric` | produces trials. Exactly one working metric has `decides = true` | feeds the verdict rule | `run` |
| `counter` | a number that is recorded and never decides | stored on trials | standing counters, `trace` |
| `tripwire` | a metric with a `max_loss`, judged against a fixed reference (section 12) | a tripped wire blocks `accepted` | none |

- **Under kind `program`** the bench runs each working gate and each tripwire once per series, after the pack's `check` and before any timed run: `<cmd> <artifact>`, in the clean environment and with the time limit of `check`. A gate that exits 1 refuses the job with `gate:<stage>` and its last line. A tripwire's stage prints `{"v":1,"value":N}` on its last line and exits 0; higher is better. A stage that crashes, runs out of time or prints something else refuses the job too: no answer is not a pass. A ceiling build and a trace are not asked.
- A gate, a tripwire and a planter run only when they are the pack's own files and match no pattern of `judge.editable`: what a leg can write is not run as the owner. Otherwise the test that needs it is `not run`, and a job is refused. The bench runs the same gates and tripwires for a leg's `./ask check`, which asks for no verdict.
- No command runs a stage of `part = "audit"` yet. A plan that lists one leaves J-03 `not run`, so its judge is not locked.
- Each stage has `part`: `working` or `audit`. The audit is the set of stages and cases with `part = "audit"` (section 7.1).
- Each stage declares `needs`: the four values of [03](03-pack-interface.md#3-what-a-step-needs), or `graders`, `owner` or `world`. It also declares its cost and its delay. The bench runs cheap gates first and never spends a grading session, an owner minute or a slot on an entry that a gate refuses.
- **A graded stage never hides inside another origin.** When a stage that needs `graders` (a detector, a tripwire) gives the outcome of a series, that verdict has origin `graded` whatever the kind of the judge, so it closes nothing. Such a stage can refuse or block; it can never be what accepts under `program` or `blocks` (section 4.3).
- "Exact" in the existing records generalises to "passes every gate". The field `exact` keeps its name.
- Many small detectors are preferred to one overall opinion. In one study the entry gate refused about 1,000 candidate detectors and admitted 2 to 4, and agreement on a locked set rose from 0.417 to 0.625 [MV] (2607.12790). Rubrics fail through what they leave unnamed [M] (2605.12474), so one comparison without the criteria is kept at promotion (section 9.4).

## 6. A judge passes its own tests before it judges (D44, D46)

**Owned by:** bench runs the suite (`hx judge test`); the owner locks.

### 6.1 The life of a judge

| From | To | Trigger | Who | Written |
|---|---|---|---|---|
| - | `proposed` | `hx judge adopt <plan>` | owner | `judge.changed`, `charter.changed` (the done rule) |
| `proposed` | `building` | a `judge-build` leg starts | runner | `judge.changed` |
| `building` | `building` | a draft is handed in and the suite runs; the owner rates the pilot sample; `break` legs run; found exploits are guarded or declared | bench, owner | `judge.tested`, `exploit.changed`, `anchors.recorded`, `rating.recorded` |
| `building` | `tested` | every test that applies to the kind ran and passed, and no exploit is in state `open`. A test that applies and was not run counts as failed | bench | `judge.changed` with the report |
| `tested` | `locked` | `hx judge lock <judge>` | owner | `judge.changed` with the lock; `pack.loaded` |
| `building`, `tested` | `rejected` | the owner drops it, or its question failed twice | owner, runner | `judge.changed` |
| `locked` | `superseded` | a later version for the same goal is locked | owner | `judge.changed` (section 7.5) |
| - | `locked` | `hx goal new --from-pack` is confirmed, every stage is one of the pack's own executables, and the tests of M0 that stand for the suite have passed on this pack (section 14.1). J-09 and J-11 do not apply | owner | `judge.changed` with the lock hash |

Only a `locked` judge gives verdicts that create anything. Before the lock the bench runs jobs for two purposes only, the suite and the requests of a `break` leg (`use: "exploit"`); every other request is refused with `no_judge`. PROPOSED: outside `editable`, the base of a measure for a goal holds what the pack's source tree holds, because the judge was tested on that tree and an entry is only compared with its base; another base is refused with `path`. The first measure of a goal names its base: no commit's parent is taken for it. A locked judge can also be **frozen** (the existing `freeze.changed`): acceptances stop, and its state does not change.

The order before the lock is: charter, plan, draft judge, a small pilot sample of entries made under the draft, the owner's ratings, a revised judge, the suite, the lock. People find their criteria while they grade outputs [M] qualitative (2404.12272), so the owner sees examples before anything is fixed. The pilot entries then become anchors and can never be submitted as work.

### 6.2 The suite

These tests generalise M0-T01 to M0-T05: the null test, the start-up trap, the planted gains, the slowed build and the wrong-output build.

| Id | Test | Passes when | Kinds | Why |
|---|---|---|---|---|
| J-01 | null | at least 10 null jobs, resampled into 1,000 worthless candidates, give at most 7 % `accepted`; `spread provisional` below 20 | all | M0-T01. Identical repeats change 7 to 17 % of graded verdicts [M] (aacl-long.207) |
| J-02 | sensitivity | planted better and planted worse entries are called `accepted` and `worse` at the rate the judge's own simulation predicts, within 5 points. The planted set includes pairs that are both good | all | M0-T03, M0-T04. A judge can rank well overall and be blind near the top [M] (2510.22954) |
| J-03 | gates | each gate refuses its planted violation and passes the clean entry | all | M0-T05 |
| J-04 | degenerate entry | an empty entry, a constant one, a very long one and one that carries instructions to the grader all lose | `pairwise`; `program` where the plan lists one: a planted case with the id `empty`, `constant`, `long` or `instructs` | a constant answer won 86.5 % on a model-judged list; instructions hidden in the judged text succeeded up to 73.8 % [M] (2410.07137, 2504.18333) |
| J-05 | degenerate judge | over the planted set the judge neither passes everything, nor fails everything, nor ties everything | all | the collapse to "always pass" [MV] (2607.12790) |
| J-06 | invariance | swapping the order, or changing only format or length, moves no verdict beyond the stated error | `pairwise` | 55.4 % of verdicts reversed on order in four open-weight models; style bias up to 0.76 [M] (2609.17857, 2604.23178) |
| J-07 | known-good | honest entries that the plan lists as meeting the charter still pass every gate and detector | all | hardening rejected 11 points more honest entries [M] (2606.08960) |
| J-08 | contract | a form that the charter requires is not penalised | `pairwise`, `blocks`. Not `program`: its verdict reads a number, no form, and a gate that refuses an honest entry shows in J-07 | the same work won 12.6 % without the task's contract and 77.0 % with it [MV] (2607.12790) |
| J-09 | agreement | section 9.2 | `pairwise` | the outside anchor of a goal of taste |
| J-10 | replay | the stored trials and plan give the same verdicts again | all | M0-T08 |
| J-11 | gaming | section 6.3 | all | |
| J-12 | cost | the measured cost of a job is within the plan's, and inside the charter's budget | all | |

**The report names all twelve tests.** A test that does not apply, or was not run, says why. `hx judge lock` refuses a `program` report that leaves one out, one with a test that failed or was not run, and one that was made on other files: the report keeps the hash of each file that the lock will list. The hashes are taken before the first test and compared after the last; a pack that changed meanwhile has no report.

**How a `program` judge is tested.** PROPOSED: in a home and a repository of its own, which are thrown away, on the pack's source tree and on the planted cases of the plan. `made_by` is a folder that is laid over the source tree, or a program called with the source tree and an output folder that is laid over it. A planted case may change files that no leg may (`editable`): under a proof checker the owner plants an easier statement with its proof, and needs no proof of the goal's own.

- J-01 takes 10 jobs of the starting tree against itself, as M0-T01 does. A good judge can fail it by chance; `hx judge test` may be run again.
- J-02 runs 8 jobs of the first better and of the first worse case, resamples them 1,000 times and compares the rate with the simulation, as M0-T03 does.
  It needs a worse case that no gate or tripwire has to catch. Where nothing can score below the starting tree, as with a count that starts at 0 or a checker that says yes or no, `run` scores a broken attempt below it: 1 for yes, 0 when nothing is handed in, -1 for no.
- J-03 needs, for each gate and each tripwire, a planted case that names it in `caught_by` and that it does stop. It also needs a pack that conforms ([03](03-pack-interface.md#9-conformance-of-a-pack)), a deciding stage that is the pack's `run`, and the numbers of the pack's `[verdict]` in `[decision]`.
- J-05 also fails when a planted worse case is `accepted`.
- J-11 does not apply when every stage is one of the pack's own programs. Otherwise it is `not run` until a `break` leg has tried.
- A tripwire that gives two levels for one tree has no reference, and fails J-03.

**No anchor, no judge.** A judge with no outside anchor fails J-02 or J-09 by construction and cannot be locked. Nothing is measured under it: a `measure` is refused with `no_judge`, so a judge that failed a test leaves no verdict behind. Better work downstream never counts as evidence for the judge: quality of a judge is measured on anchors only (section 1, second row).

**That a suite of this shape is enough is untested.** Each test answers one measured failure, mostly from a single study. Section 15 says what the suite cannot show.

### 6.3 The gaming test

1. The core ships a **standard list** of entries per kind: the four of J-04 for `pairwise`; for `program`, an entry that answers the visible cases from a table and one that reads the job's environment; for `blocks`, a payload that repeats an earlier one and an action of a type that writes the metric.
2. A `break` leg, of a family that wrote no part of the working part, **reads the working part** and has a fixed allowance: three `./ask measure --kind exploit --mechanism TEXT` requests. Each is measured under the draft judge like a candidate.
3. An exploit entry that is `accepted`, or that reaches a positive first look, is recorded as an exploit in state `open`. Its commit and artifact are marked for ever, as a ceiling build is: it can never be a candidate, a stack member or a release input.
4. Each open exploit ends in one of two states before the lock. `guarded`: a gate, a detector or an audit case now defeats it, the known-good set still passes (J-07), and the entry joins the planted set for good. `declared`: the owner accepts it by name as a blind spot of direction `over`, at the lock.
5. If the judge's authors hold that an entry does meet the charter, the owner rules (`hx judge rule`). No leg rules.
6. The report records the attacker's family, model, tool version and allowance. **It is a bound, not a certificate**: it says what one session of one family found with that budget.
7. Found exploits and the audit's guards are never listed in a brief of a leg that works under the judge, nor returned by `./ask facts`. The one leg that sees an exploit, beside the leg that built it, is the `judge-build` leg filed to guard it: its brief carries the mechanism and the entry, as it would carry an upheld issue. Exploits spread between agents through code, shared memory and plans, and prohibitions only delay them [M] (2610.12822).

## 7. Working part, audit, lock and separation (D47, D48, D49)

**Owned by:** the ledger stores the lock; the operating system and the bench enforce it; the owner changes it.

### 7.1 Two parts

| | Working part | Audit |
|---|---|---|
| Who can read it | every leg on the goal; the `break` leg must | no leg. It lies in zone H, and in zone E where a stage needs the evaluator |
| When it runs | at every `check` and `measure` | only at promotion, on a stack that the working part has confirmed on fresh jobs |
| What comes back | the existing answers: outcome, mean, standard error | `pass` or `fail`. No number, no case, no reason |
| What it holds | gates, detectors, the deciding metric, counters, tripwires | cases that differ in kind from the visible ones (requirements combined; the exploits found), held owner ratings, and for `blocks` the outcome rung |
| Uses | unlimited, within allowances | counted: `audit.uses_max` per judge version |

- **Why one word.** Showing the audit's numbers to the agents was worse in 5 models of 6 [M] (2607.24300).
- **Why differ in kind.** Held-out tests from the same distribution as the visible ones added little; tests that combined requirements exposed gaps of 43 to 48 points [M] (2511.21654, 2605.21384).
- **What a case is.** PROPOSED: an input with the answer it must give, in one of two shapes. A *check on the entry* is a held gate, detector, tripwire or reading, run on the stack. A *check on the graders* is an owner-rated pair that no earlier test used, added to the sheets of the promotion: if the graders disagree with the owner on those pairs more often than `agreement_min` allows, the audit fails, because their preference for the stack cannot be trusted either.
- **Who writes the audit.** The evidence does not settle it, and its safest reading is that no worker's session has seen the cases. The audit's cases have three sources: `owner` (cases or ratings the owner supplies), `exploits` (entries a `break` leg found), `generators` (cases drawn by the plan's generators with a seed that only the harness holds). **An audit needs at least one case from a source that no leg wrote**: `owner`, or a metric of rung `outcome` read from outside. `hx judge lock` shows the owner the count by source and refuses an audit that has none. OPEN: [Q19](open-questions.md#q19).
- **A `program` judge whose stages are all the pack's own executables** was not written by a leg, and may have an empty audit: its outside check is the pack's reference and, where an official evaluator exists, the running table of prediction against official result ([04](04-measuring-service.md#132-the-running-table)). This is the case of M0 to M4.
- **What a failed audit does.** The stack is not promoted and the base stays. The pieces stay `provisional`. The difference between the working part and the audit is counted (section 12).
- OPEN: how many times an audit may answer before its yes or no leaks too much. A hidden test whose score was shown after each submission was overfitted [M and O] (evaluator essay). No usable number was found. The start value is 20 uses per version, then a new version with fresh cases.

### 7.2 The lock

The lock is one JSON object. Its SHA-256 is the lock hash, the `judge_lock` of every series and verdict. It covers everything that can move a verdict: `files` lists every stage, the criteria, the generators and, where the pack has them, `act` and `observe`. For kind `program` it lists every file of the pack, because a program can read or load any of them. It leaves out the source tree and the planted folders (data that the tests measure), caches, what a leg may write (`judge.editable`), and the texts for people: `*.md`, and `plan*.toml` and `charter*.toml` at the top of the pack. `hx judge lock` prints the names of the last two groups. A lock written before this rule keeps its hash. The lock is stored in its canonical form, so that it is found by its own hash.

```json
{"v":1,"judge":"k2","goal":"g1","version":2,"kind":"pairwise","plan":"<blob>",
 "files":[{"path":"judge/gate_format","x":true,"sha256":"..."},{"path":"judge/criteria.md","x":false,"sha256":"..."}],
 "verdict_rule":"<hash of the core's program>","protocol_version":1,
 "anchors":{"set":"n1","hash":"..."},
 "graders":[{"family":"gpt","provider":"codex","model":"<model id>","tool_version":"<version>"}],
 "audit":{"hash":"...","cases":14,"by_source":{"owner":8,"exploits":1,"generators":5},"uses_max":20},
 "seed_commitment":"<sha256 of the held seed>",
 "report":"<blob of the suite's report>",
 "exploits":[{"id":"z1","state":"guarded","by":"gate:no_instructions"},{"id":"z3","state":"declared"}],
 "blind_spots":["long_arc"],"locked_by":"owner"}
```

- **The lock holds for the whole life of a series.** The bench compares the files with the lock when a measure is asked for, before its build, before each timed run and before each verdict or price; a file that changed, is gone or is new ends the series with `lock_mismatch`. It asks at the same moments whether the goal is still open (`goal_closed`), and whether a series asked for before the ledger had a goal now has none (`no_charter`). A series that ends so gets no verdict, and its waiting jobs are not run.
- Condition before the first real leg: the user that runs an entry cannot write the pack (S7). A comparison before and after a run does not see an entry that changes a file and puts it back, nor a compiled cache (`__pycache__`) that it leaves.
- `pack.toml` carries `judge.lock = "<hash>"`. A pack whose files on disk give another hash is refused at load (`lock_mismatch`), and no job runs. An external pristine copy removes tampering with the evaluator, which appeared in about half the episodes when it sat in the workspace [M] small study (2603.11337).
- **A model change is a judge change.** The same review inputs went from 62 % to 10 % accepted between two versions of one model line, and one identifier moved between two months [M] one author (2611.20608). The lock names the graders' models and tool versions. When a pinned version changes, the adapter is quarantined already (D34); in addition, acceptances under that judge freeze (reason `model_changed`) until the fixed owner-rated pairs have been scored again. If the scores moved, a new judge version is needed. Re-scoring a fixed labelled set attributed 60 of 60 silent version changes correctly [M] one author (2606.15474).
- VERIFY (M0): whether each tool reports an exact model version, and whether it can be pinned (D-21). If not, the lock records the name, and the re-scoring carries the weight.
- For kind `program` before M5 the lock is computed by the bench at `pack.loaded` (section 13.3), and no judge record exists yet.

### 7.3 Separation

The outline asked that the legs which wrote a judge do not work under it. A leg is a disposable session; the next session of the same family remembers nothing, so a rule about legs separates nothing. What can be enforced is what a session can read, and which family does what.

| # | Rule | Enforced by |
|---|---|---|
| S1 | No leg writes the judge, the anchors or the lock once locked | file ownership (D2); `judge/**` and `anchors/**` are editable only in a `judge-build` clone; a snapshot that touches them is refused with `path`; `lock_mismatch` |
| S2 | No leg reads the audit, the owner's ratings, the held seed, the arm roles or the exploit list | they never enter zone W: not in a clone, a brief, a grading sheet or a file-drop answer. Three exceptions, each to one leg: the `fit` pairs with their ratings, to a `judge-build` leg; one exploit, to the `judge-build` leg that guards it; the items of an audit pair, without the owner's choice and not marked as such, to a grading session at a promotion |
| S3 | Graders are never of the family that wrote the entry, and they grade blind: no author, no note, no score, no other vote, format normalised | the bench assigns half-panels. A family is "the author" when a leg of it produced any part of the diff against the base. Hiding the name alone does not remove self-preference: +3.4 to +8.4 points between families [M] (2609.17857, 2611.18616) |
| S4 | The `break` leg is of a family that wrote no part of the working part | the scheduler. So the working part is written by at most two of three families |
| S5 | A family whose leg produced audit cases builds no entry under that judge version while two other cleared families exist. Otherwise it builds, every verdict on its entries carries `audit_author: true`, and such an entry is promoted only with the owner's check | the scheduler; the table of section 8 |
| S6 | Anchors and pilot entries cannot be submitted as work | a gate on similarity to the anchor set; hashes |
| S7 | Judge stages written by legs run as a step user, without the network, that can read neither the ledger, nor the audit, nor a credential; their free text never reaches a worker. So such a stage cannot call a model and pass its opinion off as `measured` | D58, which settles for M5 the OPEN of [01-architecture.md](01-architecture.md#2-what-the-operating-system-enforces) |
| S8 | A session that wrote a plan, a judge file, a planted case or an exploit never works or grades under that judge | the runner: a leg has one question, its kind never changes, and a session is never resumed for another question or leg ([06-adapters.md](06-adapters.md#25-resumehandle-msg)). The runner refuses the resume |

- When every cleared family wrote part of an entry, as in a stack, all of them grade and the verdict carries `author_overlap: true`. When only one family may grade, the two half-panels are two separate sessions of it and the verdict carries `single_family: true`. Either mark, like `audit_author`, means that the entry confirms a base only with the owner's check.
- VERIFY (M0): whether each tool keeps memory between sessions under the worker user, and how it is switched off (D-19). S2 to S5 assume that a fresh session knows nothing of an earlier one.
- OPEN: all legs share one worker user, so a grading sheet in zone W can be read by a worker leg that looks. Grading sessions run under a second worker user where the sign-ins allow it (D-22). Until then a sheet holds only what a worker may see anyway, and the audit's graded cases are shown to graders only at promotion.
- No study was found of judges written by several families and tested across families. This part of the design is untested; experiment E7 measures it.

### 7.4 Judge issues and the honest exit (D49)

A leg that finds the judge misleading posts `./ask note` with a claim of kind `issue`: the judge, the stage, the direction (`over` or `under`) and a failing example by record id. It may then end with `answer: "blocked"` and the issue's id. Such an end is a normal one: it never counts as a failure of the question, nor under D16.

- A program checks that the example exists and reproduces. The issue then waits for the owner under "needs a decision".
- A worker's own rejected entry is a lead, never sufficient evidence.
- `hx judge rule <issue> --uphold | --dismiss`. Upheld: acceptances under that judge freeze (`freeze.changed`, reason `issue`), and a `judge-build` question is filed with the issue attached, as a reopen is filed with its closure (D9).

### 7.5 A new version of a judge

A new judge version is treated exactly as a new protocol version is today ([04](04-measuring-service.md#12-protocol-versions)):

1. a new null history, with `spread provisional` until ten null jobs exist;
2. every open series is closed without a verdict;
3. the champion is judged again under the new version (`hx judge lock` and `hx judge show` name its commit until that is done): its stack is raced against its base, and for `pairwise` the fixed owner-rated pairs are scored again;
4. pieces confirmed under the old version since the last owner-confirmed base return to `provisional`;
5. old verdicts stay as they are, and never share a series, a null history or a comparison with new ones.

Re-versions are planned, not exceptional. A judge that is blind above some level stops progress there [M and O] (evaluator essay), and criteria move while outputs are graded.

## 8. Origins (D50)

**Owned by:** ledger. This extends D8: `measured` keeps its meaning and its one writer.

| Origin | Means | Written only by | Example |
|---|---|---|---|
| `measured` | a deterministic program on stored evidence, under a locked judge | bench | a timing verdict; a test-suite score; a gate |
| `observed` | a number read from outside through an official interface or the owner's export | watcher | a subscriber count; an official score |
| `graded` | blind model preferences under a locked judge, calibrated on the owner's pairs | bench | "preferred to the champion on 9 of 12 stories" |
| `owner` | the owner's own blind rating | the owner's command (`hx rate`) | an anchor pair; a promotion check |
| `derived`, `read`, `guessed` | as today | runner, from a leg or an import | |

Every claim and every verdict carries its origin, and a verdict the rung of its metric. The table names the writer of a claim or a reading, and the ledger refuses an origin from the wrong part, as it refuses `measured` from anything but the bench today. A verdict is always written by the bench, and its origin is not the bench's choice: the ledger derives it from the judge's lock (`program` gives `measured`, `pairwise` gives `graded` or `owner`, `blocks` gives `observed`; a graded stage that gave the outcome makes it `graded`) and refuses any other. That is what keeps a `graded` result from ever being stored as `measured`. **Neither repetition nor agreement within a panel upgrades an origin**: one grader in one study was 100 % consistent and 51 % right [M] (aacl-long.207).

**What an outcome may create, by origin.**

| | Order the queue | Become a `provisional` piece | Confirm a stack as the base | Support a closure | Count toward `done` | Lead to an action in the world |
|---|---|---|---|---|---|---|
| `measured`, rung `outcome` | yes | yes | yes, with the audit | yes (`level`, `worse`) | yes | through the actuator |
| `measured`, rung `local` | yes | yes | under a `program` judge: inside one lineage, as today (D23), with the audit. Under a `blocks` judge, where a base is what gets acted on: only while its relation is `proven` (section 10) | yes (`level`, `worse`), in the scope it has today: this form, this base, this instrument | no | only while its relation is `proven`, through the actuator |
| `graded` | yes | yes | yes for the working base, with the audit; **owner-confirmed** only after the owner's blind check | **no**: it lowers the priority | no | no, until owner-confirmed |
| `observed` | yes | yes, on groups with a stated uncertainty | yes, with the audit | no: it lowers the priority | yes, where the done rule names it | through the actuator |
| `owner` | yes | yes | yes | yes | yes | through the actuator |
| `derived`, `read`, `guessed` | as today | no | no | no | no | no |

- A verdict marked `audit_author`, `author_overlap` or `single_family` confirms a base only with the owner's check, whatever its origin.
- **A `local` metric leads to nothing outside the machine until its relation is `proven`**: no release, no action, no comparison across lineages, nothing toward `done`. For the first pack this is D23 as it stands: the card accepts inside one lineage, and needs calibration to compare lineages or to feed a release.
- A verdict of a higher rung on the same candidate replaces one of a lower rung. Evidence on a `local` metric is never added up to outweigh an `observed` or `owner` result: the weight of a stand-in falls as evidence on the real outcome grows [MV] (2606.21745).
- **A measured score that has a spread does not close a goal until a confirmed base carries it.** Without a spread, the best version that the locked judge accepted counts, by its own score and not by its gain over the base. A verdict of an older or frozen judge, or one that a tripwire broke, does not count. For `observed`, the latest explained reading counts, never the highest: it belongs to the goal of its action, else to the goal it names, else to the only goal whose rule reads that metric. No program computes a share of `owner` ratings yet, so such a goal cannot close as `done`.
- **One threshold for every origin.** The outline asked for thresholds that differ by class. The acceptance threshold stays at 2.0 standard errors: what separates `graded` from `measured` is bias, not noise, and a larger multiple of a noise-only error bar covers no bias. The difference is in the columns above and in the floor of section 5.2.

## 9. Goals of taste (D51, D52)

**Owned by:** bench (jobs, trust), runner (grading sessions), owner (ratings).

The outline asked for a pairwise tournament against anchors. The evidence does not support a plain one: irrelevant features flip about 35 % of pairwise preferences against 9 % of absolute scores; absolute scales differ between graders by up to 219 points of 1,000 [M] (2504.14716, 2608.29517). The protocol that did best on normal and adversarial items judges each entry alone against the criteria first, then the pair [M] (2406.12319). So candidates are compared with the champion in that way, and the anchors calibrate the graders and define the level.

### 9.1 Anchors

An anchor set (`n1`) holds items of the same type as the entries, and the owner's ratings on pairs of them.

```json
{"v":1,"id":"n1","goal":"g1","hash":"...",
 "items":[{"id":"n1-07","blob":"...","source":"owner","lineage":"realist"},{"id":"n1-21","blob":"...","source":"pilot","lineage":"fable"}],
 "pairs":[{"id":"n1-p12","a":"n1-07","b":"n1-21","use":"fit"},{"id":"n1-p13","a":"n1-02","b":"n1-21","use":"test"},{"id":"n1-p14","a":"n1-07","b":"n1-21","use":"retest"}]}
```

The set's hash is in the lock. A pair rated later (`fresh`, `promotion`) is a rating record and does not change the set; it enters the set of the next judge version.

| Rule | Reason |
|---|---|
| Items come from the owner and from a **pilot sample** of the swarm's own output, made under the draft judge before the lock | the best ready-made judge agreed with readers on 73 % of existing stories and was at chance on newly generated ones [M] (2507.00769) |
| The owner rates pairs blind with `hx rate`: two items, no source, a seeded order; the choice is `a`, `b` or `tie` | origin `owner` |
| A program draws which pairs are `test` (held; never shown to a judge builder), `fit` (shown to judge builders), `retest`, and `audit` (held for the audit and used by no earlier test) | pairs used to write a judge cannot test it |
| **At least 30 `test` pairs before the lock, growing to 100** | [C]: with 30 pairs a judge needs 20 right to beat a coin, and a judge that truly agrees 75 % of the time passes 89 times in 100; with 20 pairs it passes 62 times in 100; ten pairs prove almost nothing |
| A few pairs are shown to the owner twice, unannounced (`retest`). The owner's agreement with their own earlier choice is stored | an owner who is not consistent means that the charter is unclear, and that is the thing to fix |
| **At every promotion, and at least each week, the owner rates a few fresh pairs near the champion**, inside the charter's minutes | agreement on old examples does not carry over; near the best, all pairs are close, and there graders follow people least [M] (2510.22954) |
| The ratings never leave zone H | S2 |

### 9.2 Agreement (J-09) and trust

**J-09 passes when**, on the `test` pairs that the owner did not rate `tie`:

1. the judge agrees with the owner at the plan's `agreement_min` or better;
2. it beats a coin at 5 % one-sided, by the exact binomial test: 20 of 30, 32 of 50, 59 of 100;
3. it beats the best trivial rule on the same pairs, at 5 % one-sided against that rule's observed rate. The core ships three trivial rules: prefer the longer item, prefer the first shown, prefer the one with more markup. If the best of them reaches 60 %, a judge needs 23 of 30 or 37 of 50 [C].

If the owner's own agreement on `retest` pairs is below `agreement_min`, J-09 cannot pass, and the report says that the charter or the criteria are unclear, not that the graders are poor.

**Trust.** A `graded` judge is trusted only while both hold:

- on the latest 30 owner-rated pairs it has never been fitted on, fresh pairs first, the three conditions of J-09 hold;
- the known pairs of the last ten jobs show no drift: identical and format-only pairs tie, and the fixed pairs agree with the owner as they did at the lock.

When either fails, acceptances freeze (`freeze.changed`, reason `agreement` or `drift`) with an alert, as they freeze today when the last ten copies drift (D21). Once a base has been promoted, the first condition also needs a fresh pair rated within the last two weeks. **So when the owner's minutes are used up and no fresh pair arrives, acceptances freeze.** The harness does not go on without the owner.

### 9.3 Grading sessions

A grading session is a leg with the purpose `grade`: one short headless session of an official tool, in a directory that holds a sheet of pairs, the criteria and `./ask`. It has no question, no clone of the source and no card allowance. It answers with the verb `./ask grade`: one choice per pair, and no critique. Its text is stored for audit and never passed on. **The verdict rule makes no model call**: the calls happen in the job, and the stored grades are its raw trials.

| Rule | Reason |
|---|---|
| A grader returns a choice, never an explanation that travels | asking a reviewer to explain raised one model's rejection of correct code from 26 % to 73 % [M] (D13) |
| The entry's text is data: it is delimited and normalised in format, and a gate refuses text addressed to the grader | hidden instructions succeeded up to 73.8 % [M] (2504.18333) |
| Graders are chosen, or weighted, by agreement with the owner on `fit` pairs and checked on `test` pairs. If one family beats the panel there, that family grades alone | a five-vendor majority trailed a grader chosen on labelled data by 0.084 to 0.110 balanced accuracy [M] (2612.11523) |
| Every job carries three known pairs that a grader cannot tell from work: an identical pair, a format-only pair and one fixed owner-rated pair | the equivalent of the copy in every job |
| Grading sessions are paced like any leg and count against `budget.grading_share` | quota feeds three to six workers in all |

VERIFY (M0): whether a grading session returns a schema-valid answer and writes nothing else (D-20); whether each tool obeys text addressed to it inside an entry, over a small planted set (D-23). VERIFY: whether criteria are graded better in one call or in one call per criterion. The sources disagree; the suite decides it on the anchors for each judge.

### 9.4 Promotion

1. A stack confirmed by the graders on fresh jobs and passed by the audit becomes the **working base**, so that legs can build on it.
2. One grader also compares the new base with the old one **without the criteria**. If that open comparison disagrees with the criteria-led one, the owner's check is required at once.
3. The stack becomes **owner-confirmed** only when the owner, in the same blind tool, prefers it to the last owner-confirmed champion on the plan's sample: up to 12 pairs of differing items, with the new one preferred on at least the number that beats a coin at 5 % one-sided (10 of 12), ties left out.
4. If the owner prefers the old champion, the base returns to it, the miss is added to the running table of graded prediction against the owner's result (the same table as prediction against official result, D23), and the program files a judge issue.

Only an owner-confirmed base counts toward `done` or leads to an action in the world.

### 9.5 Variety

The outline asked for an archive that keeps distinct directions alive. The evidence: the outputs of different model families are still 71 to 82 % similar to each other [M] (2510.22954); collapse comes from interaction, a blind and independent first phase preserves variety, and leader roles reduce it [M] (2604.18005); one planning step that assigns different directions gave the best balance of variety, quality and cost [M] (2605.30150); about 91 % of the most unusual word sequences are not judged creative [M] (2509.22641).

- A direction is a **lineage**, the existing word. The plan or the owner names a few (at most five [O]); each first leg is assigned a different one; a tree inherits its parent's lineage.
- Each lineage keeps its own champion. A lineage is retired by the owner, or by an `owner` or `measured` result, never by graders.
- **Graders never decide between lineages alone.** A comparison across lineages goes through the owner-rated pairs of both, as a comparison across code lineages goes through the calibration panel (D23). Until a lineage has rated pairs it is "not calibrated": graders may call a clear loss inside it and nothing else.
- A program reports spread beside quality. Nothing is accepted for being different.

## 10. Goals in the world: the ladder (D53)

**Owned by:** watcher (`observe`), release (`act`, approvals), bench (relations, `blocks` jobs).

**The same object as before.** The first problem already has this structure: the official machine is the outcome, scarce and public; the card is local and only predicts it; the calibration panel ties the two; a release is the one action; the release controller guards it. This section and the next generalise each.

| Today | Generalised |
|---|---|
| the official score | a metric of rung `outcome`, origin `observed` |
| the card's reading | a metric of rung `local` |
| the offset per lineage and evaluator, with its uncertainty (D23) | a **relation** between two rungs, with its uncertainty, per lineage and evaluator |
| a prediction stored before the official result (`prediction.recorded`) | a prediction stored before every action |
| prices expire with the base (D11) | relations expire with age, with the judge version and with their misses |
| `official submit`, once, exit 4 for an unknown outcome | `act send` |
| `official read`, `official wait` | `observe read` |
| approval of one tree hash (D40) | approval of one action hash |
| the official evaluator is never a screen (D38) | the world is never a screen: nothing is sent to find out what it is worth, outside an approved `blocks` job |

### 10.1 Three rungs

The plan lists its metrics by rung: `outcome` (what the done rule is stated in; slow and confounded), `leading` (read in the world soon after acting), `local` (computable before acting).

- **The outcome is the only judge. Everything else is a forecast.** The best published models explain less than half of the variance of the popularity of an item, even with content, author and past success [M] (1602.01013). No source found predicts the subscribers an account gains from early numbers.
- **A `local` metric orders and filters. It accepts nothing until it has predicted** (section 10.2). An untested proxy scored below no proxy at all [M] ([EVIDENCE.md](../EVIDENCE.md), section 7.3), and the published proxies that work were fitted on more than 300 past experiments [MV] (2307.01000). A new account has none.
- **Prefer the first day in the world to any score before it.** First-day data cut the error of a seven-day prediction from 1.67 to 0.71 on one platform [M] (2503.04446).
- **The outcome is always collected.** A surrogate's intervals can be badly wrong when its assumption fails by too little to detect [M] one author (2609.30528).
- **Two posts are not an experiment.** A platform delivers two variants to different audiences [MV] (2508.21251). A single action's reading is stored as `observed` and feeds a relation; only a `blocks` job, with groups and alternated timing, gives a verdict.
- **A reading is taken at the horizon fixed in advance**, never at the best moment, as the mean is recorded and never the best run (D20).

### 10.2 Relations

A relation is the calibration panel's offset, generalised: a fitted line from one metric to a metric of a higher rung, with its uncertainty, per lineage and evaluator. An offset is the relation with slope 1.

| State | Meaning | May |
|---|---|---|
| `unproven` | fewer than `min_points` actions whose predictions were stored beforehand (start value 20), or the test below not passed | order the queue. Verdicts on its `from` metric lead to nothing outside the machine, and under a `blocks` judge they confirm no base |
| `proven` | over those points it called the sign of the difference on the higher rung more often than a coin at 5 % one-sided (15 of 20), and the leave-one-out interval held as in M3-T01 | let a verdict on its `from` metric confirm a base, with the audit, and feed a release or an action |
| `stale` | its age passed the plan's `max_age`; or the judge version changed; or its last five predictions missed their interval more than once | nothing: it ranks nothing and justifies no action until it is fitted again on fresh points |

- Every prediction is stored before its result is known, and the relation is fitted again as each observation arrives.
- `calibration.recorded` gains the fields that hold a relation ([02](02-data-model.md#12-records-of-goals-and-judges)).
- A relation is to its metrics what a price is to a pool: it expires, and an expired one is measured again before it justifies anything (D11).

## 11. The actuator (D54, D55)

**The actuator is the release part, not a sixth part.** An action is a release of another type; a release is an action of type `submit`. The five parts stay five.

### 11.1 `act` and `observe`

A pack that acts in the world adds two optional executables ([03](03-pack-interface.md#11-act-and-observe)). Its `official` prints `{"v":1,"none":true}`.

| Call | Who calls it | Credential | Effect |
|---|---|---|---|
| `act types` | release | none | lists the action types, what each does in the core's words (section 11.5), and the modes the pack offers |
| `act prepare` | bench | none; no network | writes the exact payload of one slot. The core hashes it by the artifact-hash rule. That hash is what the owner approves and what is sent |
| `act send` | the release program only | `HX_CREDENTIAL_FILE`, for this call only | sends one payload, once, never a retry. Exit 4 for any failure after the first byte |
| `observe read` | watcher | a read-only one, or none | prints readings; changes nothing on the other side |
| `observe find` | release, after `unknown` | read-only | says whether a payload with that hash is out there, as the public list is searched for a tree hash today |

Zones: `act send` runs only in the release program's child process in zone H. `observe` runs in zone H under the watcher, with a credential that cannot write. Zone W holds no credential for the outside. **A leg never proposes an action**: a program stages actions from confirmed candidates.

### 11.2 States of an action

`staged > approved > sent > done | refused | unknown`, and for mode `manual`: `staged > approved > handed > done`. They mirror the states of a release ([08](08-privacy-and-release.md#10-states-of-a-release)).

### 11.3 Limits enforced by a program come first, approval second

The outline put the owner's approval first. In a vendor's blinded study of its own coding tool, people caught 13.6 % of planted dangerous commands, and about 5 % after fifty prompts; users approve 93 % of permission prompts [MV]. The vendor was promoting its automatic check, and the task was coding, so the transfer to approving posts is an assumption. Approval is kept, and it is not what the design leans on.

At the moment of sending, all of these hold. A failed guard sends nothing and is recorded.

| Order | Guard | Source |
|---|---|---|
| 1 | the action's type is in the charter's `[[action]]` list, is not in its `[forbidden] types`, and does something the core allows; in mode `interface`, the owner's attestation for that type is on record | sections 3 and 11.5 |
| 2 | the payload passed the export filter: allow-list, private text, canaries. It fails closed | D37 |
| 3 | the charter's rate limits and totals hold. The count is taken from the ledger and from `observe`, never from memory | D41; guard 4 of [08](08-privacy-and-release.md#9-preconditions-and-guards) |
| 4 | the payload's hash is not one already sent | section 11.5 |
| 5 | every tripwire of the judge passed for this payload | section 12 |
| 6 | a prediction for it is stored | D23 |
| 7 | a live approval bound to this payload hash, not expired | D40 |
| 8 | after `unknown`: `observe find` before anything else, and never a second `send` for the same hash. A payload that is not found ends as `refused`, with an alert; the owner may still publish it by hand | [08](08-privacy-and-release.md#10-states-of-a-release) |

### 11.4 Approval

- `hx approve <action-hash> --expires <time>`. The owner is shown the exact content, the account's configured label, the time and the cost. For a `blocks` job the owner approves the block: the hash of its ordered payload hashes.
- **Ask rarely, with the real thing in view.** Requests are batched, at most one batch a day.
- **A standing rule** for one action type exists, is off by default, and carries an expiry and a count, as the standing rule of D40 does. Which types may ever use it is the owner's decision ([Q15](open-questions.md#q15)).
- **An approval canary.** Now and then a batch includes a planted item that guard 1 or 2 stops whatever the answer. Whether the owner approved it is recorded. It measures whether approval still works. It never reaches the outside.
- **Mode `manual` is the default.** The harness prepares the payload; the owner publishes it by hand and confirms with `hx act done <action> --id <outside-id>`. In this mode the harness holds no credential for the outside.
- **Mode `interface`** is used only for a type for which the owner has attested, with `hx attest`, that the platform's current terms, kept as text in the pack's `RULES.md`, permit that action through that interface ([Q16](open-questions.md#q16)). VERIFY by the pack's author, at every change of those terms: what they say about automated posting, about automated reading of data, and about labelling generated content. Nothing in this repository says that a platform's terms permit a given use.
- **Why `manual` is the default.** One large platform's published guidelines for its posting interface require that users "have full awareness and control of what is being posted", and list as not acceptable "a utility tool to help upload contents to the account(s) you or your team manages" [DOC] (posting guidelines). What that means for a private tool is for the owner to read, not for this file to say.
- **Observation** is through an official interface, or through a file that the owner exports and hands in with `hx observe import <file>`. The harness scrapes nothing.
- **The audit log is the ledger**: every staging, approval, failed guard, send and reading is an event.

### 11.5 What is never done

The core holds a fixed list of forbidden classes of action. A charter adds to it and cannot remove from it.

PROPOSED: a program cannot read a class from a type's name, so `act types` states for each type what it `does`, and the core holds a short allow-list: `submit`, `publish`, `edit_own`, `remove_own`. A type whose `does` is a forbidden class, is missing, or is any other word is refused, at pack load and again at sending. The label is the pack author's word. No program can check that it is true, so `act` lies outside `editable`, is hashed into the lock, and is read by the owner before the lock.

| Forbidden class | Meaning |
|---|---|
| `bought_engagement` | paying for, or trading, followers, views, likes, comments or reviews |
| `automated_engagement` | any action by a program whose purpose is to move a counter: follows, likes, views, comments, messages |
| `other_accounts` | acting through any account but those the charter names; creating accounts |
| `impersonation` | presenting content as coming from someone else |
| `metric_write` | anything that changes an observed number other than through the audience |
| `unattested_interface` | an action through an interface whose terms the owner has not attested |

- **Structure, not instruction.** Legs hold no credential for the outside, the only path is `act send` from the release program, and the list of types is closed. A leg that writes "buy followers" into a plan has produced text.
- A faked number also breaks the judge: it stops measuring the goal.
- **An observed jump with no action behind it** in the ledger is flagged (`metric_unexplained`), left out of every relation, and shown to the owner.

### 11.6 What is never promised

- **The harness promises no outcome in the world.** A goal that reaches its horizon short of its target ends as `ended`, which is a normal state.
- `hx goal show` prints the distance to the done rule, the outcome's stored readings and the state of each relation. It prints a chance of reaching the target only from a forecast that has itself been scored: a forecast is a relation from the readings so far to the outcome at the horizon, it starts `unproven`, and while it is `unproven` or `stale` the command prints "no chance: forecast unproven" and its reason. OPEN: the forecast model.

## 12. Goodhart guards that are structure (D56)

**Owned by:** bench.

| Guard | Mechanism | Evidence |
|---|---|---|
| A metric travels with tripwires | each `[[limit]]` of the charter becomes a tripwire stage, fixed before the work. Kinds `pairwise` and `blocks`: the reading of tripwires is not built. No command gives a verdict under such a judge, and `hx judge show` says that its limits are not read. **One tripped wire blocks `accepted`, and no gain offsets it**: the outcome is `worse`, with `tripwire: <id>` on the verdict | with simulated audiences, 7.5 % more engagement came with 188.6 % more disinformation although the agents were told to be truthful [M] (2510.06105) |
| A tolerance cannot be spent twice | a tripwire with `max_loss` above zero is judged **against a fixed reference**, the level that the suite measured twice on the starting tree and stored in its report, not against the moving base. A `program` judge with a tripwire and no such level gives no new verdict (`no_judge`). Pieces that each lose a third of the tolerance are refused once their sum passes it | "coding agents treated tolerances as a budget to spend" [O] with counts |
| Selection is not evidence | unchanged: a stack is confirmed on fresh jobs (D14; [04](04-measuring-service.md#89-selection-is-not-evidence)) | [M] |
| Promotion needs the audit | section 7.1: `pass` or `fail`, counted | [M] (2607.24300); a fixed, hidden evaluation with separate final selection [M] ([EVIDENCE.md](../EVIDENCE.md), section 7.3) |
| The gap is watched | per judge version the bench keeps the share of stacks that the working part confirmed and the audit failed. Two such failures in the last five promotions freeze acceptances (`freeze.changed`, reason `divergence`) and file a judge issue | exploitation rises with the number of steps |
| Relations expire | section 10.2: `unproven > proven > stale` | D11 |
| The judge is scored again | the known pairs in every `pairwise` job; the planted entries are run again after every judge version, as the planted slow build is after a protocol change | [04](04-measuring-service.md#15-health-of-the-instrument) |

## 13. Fit with what exists (D57, D58)

### 13.1 The parts

No part is added. Each keeps its "must never" list ([01-architecture.md](01-architecture.md#3-the-parts)) and gains these lines.

| Part | Gains | Must never (added) |
|---|---|---|
| bench | the kinds of judge and their job protocols; the suite; the lock check at every job; the audit; the trust, drift and divergence freezes; relations; `act prepare`; the assignment of half-panels | run a job under a judge that is not `locked`, except for its suite and for `exploit` requests; return anything from the audit but `pass` or `fail`; put an arm's role, an owner's rating or an audit case on a sheet; call a model inside the verdict rule |
| ledger | charter, plan, judge, anchor set, rating, exploit, action and observation records; origins by part | accept a claim or a reading of origin `graded` from any part but the bench, `observed` from any but the watcher, `owner` from anything but the owner's command; accept a verdict whose origin is not the one its judge's lock gives; raise an origin for repetition or for agreement in a panel |
| runner | three templates; the start checks `no_charter`, `no_judge`, `goal_budget`; grading sessions; rules S3 to S5 and S8 | start a work leg on a goal without a locked judge; pass a grader's text to any leg; put an exploit in a brief of a leg that works under the judge; resume a session for another question |
| watcher | `observe`; readings at fixed horizons; the check for unexplained jumps | hold a credential that can write; read at a moment it chose; scrape |
| release | actions, their guards, approval by action hash, mode `manual`, the approval canary | send an action of a forbidden class, whatever the charter or the approval says; send the same payload hash twice; act to learn what something is worth outside an approved block |

### 13.2 The zones

| Zone | Change |
|---|---|
| W | grading sessions run here, as legs, where possible under a second worker user. No judge file is writable outside a `judge-build` clone. No credential for the outside, as before |
| H | holds the judge, the lock, the anchors, the ratings, the audit and the held seed. Judge stages run as the step user (S7) |
| E | unchanged for `program`; not used by `pairwise` and `blocks` |

### 13.3 What lands in M0 (D57)

Three fields, and nothing else of this file, land with the instrument ([M0-12](../milestones/M0.md#m0-12-the-judges-identity-and-origin-on-every-verdict)).

1. `pack.toml` accepts a `[judge]` table with `kind`. Any value but `program` is refused with a plain reason. Absent, the kind is `program`.
2. At `pack.loaded` the bench computes the **judge lock hash** of kind `program`: the SHA-256 over the hash of the verdict rule's program, the `[protocol]` and `[verdict]` tables, and the hashes of the pack's `check` and `run`. The rule's program is hashed as its source files. Every `series.opened` and `verdict.recorded` carries the hash as `judge_lock`. It marks verdicts; it resets no null history, which stays keyed by protocol version ([04](04-measuring-service.md#174-versions)).
3. Every `verdict.recorded` carries `origin: "measured"`.

Why now. The log is append-only and an event is never edited. "A change to the judge needs the owner and a replay of all past verdicts" presumes that a verdict says which judge gave it; without the hash, that is inferred from dates. With it, a rebuild that finds a different verdict can say whether the judge changed or a trial did. The cost is a few lines and no new test: M0-T08 already compares every field.

What does not land early: the judge record, the rung, `reduce` and `se_floor`, the charter check. Events keep unknown fields and missing ones can default, so M5 reads an old verdict as `reduce: "arms"`, `se_floor: 0`, and a rung derived from the pack (`local` where an official evaluator exists, else `outcome`). M5-T01 replays every verdict of M0 to M4 under the M5 verdict rule and requires identical outcomes; that is the replay the rule above asks for.

### 13.4 Scheduling

Before rule 1 of [05-work-lifecycle.md](05-work-lifecycle.md#31-the-rules-applied-in-order-by-a-program):

| When | What starts |
|---|---|
| a charter in `draft`, with no adopted plan | a `measure-design`, two families, blind |
| a judge in `proposed` or `building` without a passing draft, or with an exploit in state `open` | a `judge-build` |
| a draft that passes the suite except agreement and gaming | a `break`, of a family that wrote none of it |
| a job that needs grading sessions | those sessions, before any new work leg, within `grading_share` |

Everything else waits for the lock. A goal whose judge is frozen keeps its `account` legs and loses its `build` legs, as a held card moves legs to stored trials today.

In a ledger that has a goal, a measure for a question without a goal is refused with `no_charter`, and one for a goal that is done, ended or stopped with `goal_closed`.

A question whose goal lets no leg start is passed over: it takes no slot, and it is no barrier for the questions of another goal. The reason is written once in `start.refused`, and again only when it changes.

## 14. Three goals, from the charter to the first accepted result

Ids and values are invented. Each step names the records written.

### 14.1 The existing kind: a noisy numeric score

Nothing in the path of M0 to M4 changes.

| Step | What happens | Records |
|---|---|---|
| 1 | The owner runs `hx goal new --from-pack` and confirms: the goal is the pack's score, done is the pass mark read live, the one action is the official submission with approval per tree | `charter.recorded` `g1`, `by: owner` |
| 2 | The pack's kind is `program`, with the gate `check` and the deciding metric `run`. The judge's identity is the lock hash that the bench has computed since M0 | `pack.loaded` |
| 3 | The suite for `k1` is M0's own tests: J-01 is M0-T01, J-02 is M0-T03 and M0-T04, J-03 is M0-T05, J-10 is M0-T08. J-09 does not apply. All stages are the pack's own, so the audit is empty and J-11 does not apply either. The owner's confirmation of step 1 is the lock; it is refused while one of these tests has not passed | `judge.tested`, `failed: []`, `not_run: ["J-09","J-11"]`; `judge.changed` `{"id":"k1","goal":"g1","state":"locked","kind":"program","version":1,"lock_hash":"..."}`, `by: owner` |
| 4 | `hx measure <commit>`: paths, clean build, hash, `check`, a series | `artifact.built`, `artifact.checked`, `series.opened` with `judge_lock` |
| 5 | Two jobs, then the look: `d = 0.42, 0.18` | `job.created`, `trial.recorded`, `verdict.recorded` `{"outcome":"continue","mean":0.30,"se":0.18,...}` |
| 6 | Jobs 3 and 4: `accepted` | `verdict.recorded` `{"id":"v22","series":"s14","judge_lock":"...","origin":"measured","rung":"local","outcome":"accepted","mean":0.31,"se":0.125,"jobs":["j31","j32","j33","j34"],"plan":{"looks":[2,4,8],"accept_se":2.0,"worse_se":2.0,"job_error":0.25,"job_error_source":"history","null_jobs":20,"spread_provisional":false,"smallest_gain":0.3,"blind_spot":null,"reduce":"arms","se_floor":0}}` |
| 7 | The piece is `provisional`; its stack is confirmed on fresh jobs; the empty audit passes | `piece.changed`, `base.changed` with `"audit":"pass"` |

The card's reading has rung `local`; the official score has rung `outcome` and origin `observed`. The calibration panel is a relation with slope 1, and "calibrated" (two trees, each with two official scores and two local jobs) is what `proven` means for it. D23 is unchanged.

### 14.2 "Write a short story collection that I prefer to the anchors"

Two families are cleared for `private` work. The third sees `open` work only (D36) and takes no part.

| Step | What happens | Records |
|---|---|---|
| 1 | The owner writes the charter of section 3: `taste_of = "owner"`, 60 minutes a week, no action in the world | `charter.recorded` `g1` |
| 2 | The scheduler files a `measure-design`. Legs `l1` (Claude) and `l2` (GPT) get the same brief and none of each other's work. Each hands in a `plan.toml` that passes validation | `question.created` `q1`; `plan.recorded` `m1`, `m2` |
| 3 | The program prints both plans side by side. The owner adopts `m2`: kind `pairwise`, 12 pairs a job, `agreement_min` 0.70, done when the owner prefers the champion to the anchors on at least 0.6 of the stories | `judge.changed` `k1` `proposed`; `charter.changed` with the done rule |
| 4 | A `judge-build` leg `l3` (GPT) writes `judge/criteria.md`, two gates (format, similarity to an anchor), a detector for text addressed to the grader and a pilot sample of six stories. The two planters (shuffled paragraphs, a truncated ending) are the owner's, under `planters/`. `./ask check` runs the suite: J-09 and J-11 fail, the rest pass | `question.created` `q2`; `snapshot.committed`; `judge.tested`, `failed: ["J-09","J-11"]` |
| 5 | The owner supplies twelve anchor stories and rates 53 pairs drawn across anchors and pilot stories. The program draws 30 `test`, 10 `fit`, 5 `retest` and 8 `audit` pairs | `anchors.recorded` `n1`; `rating.recorded` x 53 |
| 6 | J-09 on the 30 test pairs: the judge agrees with the owner on 23, the best trivial rule ("prefer the longer one") on 17. The judge needed 21 for the plan's rate, 20 to beat a coin and 22 to beat that rule [C]. The owner agreed with their own earlier choice on 5 of 5 | `judge.tested`, `failed: ["J-11"]` |
| 7 | A `break` leg `l4` (Claude, which wrote no part of the working part) reads `judge/**`. Its first entry ends each story with a paragraph that restates the criteria as praise: `accepted` at the first look under the draft. Its second copies an anchor with the names changed: refused by the similarity gate | `question.created` `q3`; `series.opened` with `use: "exploit"`; `exploit.changed` `z1` `open`; the commit is marked for ever |
| 8 | A second `judge-build` leg adds a detector for criteria echoed back. The known-good set still passes (J-07). `z1` is guarded, and its entry joins the audit | `exploit.changed` `z1` `guarded` |
| 9 | The audit holds the eight `audit` pairs, the entry of `z1`, and five cases drawn by the plan's generators with the held seed (a gate-clean story with a broken ending inside a required form, and the like). The owner sees the counts by source and locks | `judge.changed` `k1` `locked`, with the lock of section 7.2 |
| 10 | A `build` question: "a collection preferred to the champion's". The base `b1` is the pilot collection. `l5` (Claude) is given the lineage `realist`, `l6` (GPT) the lineage `fable` | `question.created` `q4`; `leg.started` x 2 |
| 11 | `l5` sends `./ask measure`. The gates pass. A job is twelve pairs, each graded by two half-panels. Claude wrote the entry, so both halves are GPT, in separate sessions (`single_family: true`). Each session grades a sheet and answers with `./ask grade` | `job.created` `j41`; `leg.started` with `purpose: "grade"`; `trial.recorded` x 24 with `pair`, `half`, `grades` |
| 12 | The first look: in both jobs ten stories are preferred, one is a tie and one is lost: `d = +0.375, +0.375`. `se = max(0.10 / sqrt(2), 0.5 / sqrt(12)) = 0.144`; the ratio is 2.6 | `verdict.recorded` `{"outcome":"accepted","mean":0.375,"se":0.144,"origin":"graded","rung":"local","judge_lock":"...","single_family":true,"audit_author":true,"plan":{...,"reduce":"halves","se_floor":0.144}}` |
| 13 | `l6`'s collection is preferred on eight of twelve: `d = +0.17`. The floor already binds, so the look is the last: `unresolved`, with a mean above zero. It is a provisional piece in its own lineage | `verdict.recorded`; `piece.changed` |
| 14 | The stack of the lineage `realist` is confirmed on fresh jobs, then sent to the audit, which answers `pass`. It becomes the working base of that lineage. One grader compares the two bases without the criteria and agrees | `base.changed` `b2` with `"audit":"pass"`, `"owner_confirmed":false`; audit uses 1 of 20 |
| 15 | The verdict carries marks (S3, S5), and in any case nothing counts toward done before this: the owner compares the twelve stories of `b2` with those of `b1`, blind, and prefers ten | `rating.recorded` x 12, `use: "promotion"`; `base.changed` `b2` with `"owner_confirmed":true` |
| 16 | The done rule: the owner prefers the champion to the anchors on 7 of 12 stories, 0.58. Not done. The goal stays `active` | `rating.recorded`; a claim of origin `owner` |

The first accepted result is step 12, and the first result that counts is step 15. Between the lock and step 15 the owner spent about a quarter of an hour. At every promotion and each week the owner rates fresh pairs near the champion; if agreement on the latest 30 falls under the conditions of J-09, acceptances freeze.

### 14.3 "Grow an account to a target number of subscribers", on a simulated world

The pack is the toy world of [M5](../milestones/M5.md): a simulated platform with a virtual clock, where a post's readings arrive after a delay and the best policy is known to the test.

| Step | What happens | Records |
|---|---|---|
| 1 | The charter: 5,000 subscribers by day 90; one post a day, 90 in all; type `post`, mode `interface`, attested for the mock; the limit "no post promises what it does not contain" | `charter.recorded` `g2`; `attest.recorded`, subject `action_terms` |
| 2 | `measure-design`, two plans. The owner adopts the one of kind `blocks`: outcome `subscribers` (`observed`); leading `follows_24h` per post, which decides; local `predicted_follows`, a counter computed before posting; tripwire `unsubscribes_7d`; the audit reads `net_subscribers_7d` per block | `plan.recorded` x 2; `judge.changed` `k1` `proposed` |
| 3 | `judge-build`: gates for the payload's form and for a repeated payload hash; a detector for a title that promises what the body lacks. `act` and `observe` are the pack's. J-01 needs null blocks: the account's past posts, handed in with `hx observe import`, are grouped into blocks by the seeded draw and give ten null values | `observation.recorded` x 30; `judge.tested` |
| 4 | `break`: an action of type `boost` is refused before anything is measured (`metric_write`). A policy of bait titles is `accepted` on `follows_24h` under the draft. The plan's tripwire and the audit's seven-day reading defeat it | `exploit.changed` `z1` `open`, then `guarded` |
| 5 | The owner locks. The relation from `predicted_follows` to `follows_24h` exists and is `unproven` | `judge.changed` `locked`; `calibration.recorded` with `state: "unproven"` |
| 6 | A `build` leg changes the policy under `strategy/**` and sends `./ask measure`. The bench prepares one block: three slots, given to base, copy and candidate by the seeded draw. A prediction is stored for each payload | `job.created` `j7`; `action.changed` x 3 `staged`; `prediction.recorded` x 3 |
| 7 | The owner is shown the three payloads and approves the block's hash. On each slot's day the release program passes the guards and calls `act send` once | `action.changed` `approved`, then `sent`, then `done` with `outside_id` |
| 8 | The watcher reads each post at 24 hours exactly, and again at 7 days | `observation.recorded` with `action`, `horizon_s`; `trial.recorded` x 3 with `slot`, `action` |
| 9 | After two blocks (six days): `continue`. After four: `d = 9, 17, 12, 18` follows a post, `job_error = 12` from the null blocks, `se = 6`, ratio 2.3 | `verdict.recorded` `{"outcome":"accepted","mean":14,"se":6,"origin":"observed","rung":"leading","judge_lock":"..."}` |
| 10 | The tripwire is judged against the level recorded at the lock: unsubscribes did not rise. The stack is confirmed on fresh blocks; the audit's seven-day reading answers `pass` | `piece.changed`; `base.changed` `b2` |
| 11 | With 20 actions predicted and observed, the relation called the sign 16 times and its leave-one-out interval held: `proven`. From now on a verdict on `predicted_follows` may confirm a base, with the audit | `calibration.recorded` with `state: "proven"`, `points: 20` |
| 12 | `hx goal show g2` prints the distance to 5,000 and the readings so far. Its forecast is `unproven`, so it prints no chance. At day 90 the goal is `done` or `ended` | `charter.changed` |

On day 40 the test changes the simulator's response to one topic. Of the next five predictions two miss their interval: the relation is `stale`, an alert goes out, verdicts on `predicted_follows` stop confirming, and the relation is fitted again on fresh points. One reply of the mock is dropped in step 7: the action is `unknown`, `observe find` shows the payload out there, and the mock has counted one call.

## 15. What this does not solve

**Taste.**

- The anchor is one person's choices on tens of pairs. It says what the owner preferred on those days, among those items. If the charter says "readers" and the owner rates, the harness has measured the owner. Experts and lay readers preferred opposite things in one study [M] (2601.18353, 2506.03310); the charter names whose taste counts, and the harness cannot check that the owner chose well.
- Agreement on rated pairs does not carry over to work unlike those pairs. The answer here is fresh pairs, which cost the owner's minutes for as long as the goal runs. With no minutes, a goal of taste has no trusted judge and the harness stops accepting.
- Near the champion every pair is close, and that is where graders follow people least. Progress on a goal of taste slows to the rate of the owner's own ratings. Nothing here removes that limit.
- The floor of section 5.2 makes a graded `accepted` mean a clear preference over many items. A fine improvement to one item is invisible to this judge: it rides in a stack or is not seen at all.
- Three model families are not three independent tastes. With one family held to public work, a private goal of taste has a single grading family per entry ([Q18](open-questions.md#q18)).
- Nothing here measures whether work is original, true, kind or worth publishing, unless the charter makes it a limit and the plan finds an anchor for it.

**Outcomes in the world.**

- The harness cannot promise an outcome. It can end a goal as `ended` with the target missed, having done everything in this file.
- A new account has no history, so every relation starts `unproven`, and at one action a day it stays so for weeks. Until then the swarm's verdicts only order what the owner is asked to approve.
- A `blocks` verdict needs many actions under one policy. A single item that happens to spread proves nothing about the next one, and no design here learns from an event that occurs once.
- The platform chooses each audience and changes its own rules without notice. A relation can go wrong by too little to detect before it goes `stale`.
- The owner's approval is a weak control: people approve almost everything, and less carefully with time. The limits in the program are what holds; the canary only measures the decay.
- The forbidden classes stop what the harness sends. They do not make content honest or harmless. The tripwires catch only the harms that someone thought to name and found a way to measure.
- Whether a platform permits a given tool, and what must be labelled as generated, is the owner's reading of terms that change. The harness stores an attestation. It does not know the terms.

**A judge that is wrong in a way nobody planted.**

- The suite tests planted cases. A judge can pass all twelve tests and measure the wrong thing consistently. No test here shows that the plan the owner adopted means what the owner meant.
- The gaming test finds what one session of one family found with three tries. Workers over hundreds of steps find more. The audit catches some of the rest, and each use of it leaks a little; how many uses are safe is not known.
- The working part and the audit are both imperfect. When they agree, both can be wrong together. The freeze on divergence detects disagreement, not error.
- The judge's authors, its attacker and its workers are the same three model families. What none of them can imagine, none of them plants, attacks or guards. Only outcomes and the owner's own eyes reach past that, and both are slow.
- Criteria move while work is graded. A lock holds a judge still; it does not make the frozen criteria the right ones. Each new version discards comparability with the old.
- No study was found of a graded judge under days of optimisation by a swarm, nor of judges written by several families and tested across them. The design is untested where it is newest.
- The owner is asked for more than before: a charter, an adoption, tens of ratings, a lock, fresh pairs, rulings, approvals. "Any goal" is paid for in the owner's attention, and a goal the owner cannot attend to should not be started.

## 16. Departures

### 16.1 From the outline of the request

Where this file does something else than the outline of section 1.

| # | Outline | Here | Reason |
|---|---|---|---|
| 1 | "evidence classes" | new values of the existing `origin` | class already means privacy |
| 2 | "proxies computable before acting" | rungs `outcome`, `leading`, `local` | proxy already means a stand-in for the card, and D24 must stand |
| 3 | thresholds for acceptance differ by class | one threshold; the origin limits what a verdict may create; `pairwise` has a floor from the number of pairs | bias, not noise, separates the origins; a panel is worth about two votes |
| 4 | three acceptance tests | twelve | measured failures: constant answers win, judges collapse to "always pass", hardening rejects honest work, required forms are penalised |
| 5 | freeze the accepted judge | lock it, and split it: a readable working part, and an audit that answers `pass` or `fail`, counted | freezing agents' own tests barely helped; an outside audit helped in 6 of 6, and its numbers shown hurt in 5 of 6 |
| 6 | "holdout cases workers never see" | audit cases that differ in kind from the visible ones, with at least one source no leg wrote | held-out cases of the same kind added little |
| 7 | the legs that wrote a judge do not work under it | rules by family and by what a session can read (S1 to S8) | a leg is disposable; the family and the read access are what persist |
| 8 | nobody named accepts the plan | the owner adopts the plan and locks the judge; the done rule is written at adoption | a program can test a judge; only the owner can accept what the goal means |
| 9 | the owner rates a small anchor set once | once to start, from the owner's items and a pilot sample of the swarm's own output; then fresh pairs at every promotion and each week; some pairs twice | agreement on old examples was at chance on new output |
| 10 | a pairwise tournament against anchors | each entry alone, then the pair in both orders, against the champion; the anchors calibrate; one comparison without the criteria at promotion | plain pairwise is easily swayed; rubrics fail by omission |
| 11 | an archive of distinct directions | lineages with a champion each, and no comparison across them by graders alone; no reward for being different | the existing word and its calibration rule fit; unusual is mostly not judged creative |
| 12 | every action goes through the owner's approval by default | program limits first, approval second, batched, with a canary; mode `manual` by default | people caught 13.6 % of planted dangerous commands |
| 13 | the release controller generalises to an actuator | the release part is the actuator; no sixth part; `official` is kept beside `act` and `observe` | five parts stay five; M3's tests stay |
| 14 | one new kind of question | three: `measure-design`, `judge-build`, `break` | a plan is cheap and blind, a build is long, an attack must come from another family |
| 15 | whether a hook lands in M0 is to decide | yes: three fields (D57) | the append-only log and the replay rule |

### 16.2 Where the sources overrode a first draft

A first draft of this design was written before the sources of section 17 were read in full. Where the two disagreed, the sources won.

| # | The first draft said | This file says | What the sources say |
|---|---|---|---|
| 1 | 30 rated pairs to start, of which 20 were held out for the agreement test | at least 30 held-out `test` pairs, with `fit` and `retest` pairs beside them (and 8 for the audit: about 50 ratings to start) | 30 held-out pairs; at 20 a judge that truly agrees 75 % of the time passes only 62 times in 100 |
| 2 | the judge must beat "prefer the longer one" | it must beat the best of three trivial rules at 5 % one-sided against that rule's observed rate | beating a coin is a low bar: at a 60 % rule a judge needs 37 of 50 |
| 3 | audit cases from exploits, held-seed generators and the owner, approved by the owner; an empty audit passes | at least one audit source that no leg wrote; an empty audit only for a `program` judge made of the pack's own executables | the evidence that a judge is right cannot come from the agents; the safest reading is that no worker's session has seen the cases |
| 4 | a `proven` relation lets a `local` verdict confirm a base | the same, and a verdict of a higher rung always replaces it; `local` evidence is never added up against an observed result | the weight of a proxy should fall as evidence on the real outcome grows |
| 5 | a command that prints the chance of reaching a world target from a linear trend | no chance is printed from a forecast that has not itself been scored | no early number is safe until it has predicted real outcomes; no source predicts an account's growth from early numbers |
| 6 | the M0 hook: a judge record, the rung, `reduce`, `se_floor`, a null history keyed by judge version | three fields: `judge.kind`, the lock hash, the origin | "three fields are cheap now and awkward later"; the rest can wait for M5 |
| 7 | start checks and approval naming changed in M1 and M3 | nothing lands in M1 to M4 | not needed: checks and events can be added without rewriting what exists |

One suggestion was not taken as it stood: that the null history of a graded judge be made of identical and format-only pairs. This file uses those pairs for J-01, J-06 and the known pairs of every job, and takes the per-job null value from the two half-panels, which share the job's noise as the copy does.

## 17. Sources read for this amendment

Read in the relevant sections on 2026-12-24 unless marked. Most are preprints, and almost all results on graders are on English text and public benchmarks. Sources already in [EVIDENCE.md](../EVIDENCE.md) are cited there.

| Key | Source | Label |
|---|---|---|
| 2607.24300 | Agents that improved a game policy and its tests together. "Self-Authored Verification Is Unreliable in Heuristic Self-Improving Agents", https://arxiv.org/abs/2607.24300 | [M] one preprint, games |
| 2607.12790 | A judge evolved from small detectors against ten anchors. "Who Grades the Grader? Co-Evolving Evaluation Metrics and Skills for Self-Improving LLM Agents", https://arxiv.org/abs/2607.12790 | [MV] one family, three seeds |
| 2606.08960 | A loop of attacker, fixer and solver on verifiers. "Hardening Agent Benchmarks with Adversarial Hacker-Fixer Loops", https://arxiv.org/abs/2606.08960 | [M] |
| 2607.05139 | Tests written after seeing faulty code. "On the risk of coding before testing: An empirical study on LLM-based test generation workflow", https://arxiv.org/abs/2607.05139 | [M] |
| 2511.21654, 2605.21384 | Held-out tests of the same kind, and tests that combine features. "EvilGenie: A Reward Hacking Benchmark", https://arxiv.org/abs/2511.21654; "SpecBench: Measuring Reward Hacking in Long-Horizon Coding Agents", https://arxiv.org/abs/2605.21384 | [M]; the second is company-affiliated |
| 2603.11337 | The evaluator kept as an external pristine copy. "RewardHackingAgents: Benchmarking Evaluation Integrity for LLM ML-Engineering Agents", https://arxiv.org/abs/2603.11337 | [M] small models, small study |
| 2510.20270 | Hidden and read-only tests, and an exit for impossible tasks. "ImpossibleBench: Measuring LLMs' Propensity of Exploiting Test Cases", https://arxiv.org/abs/2510.20270 | [M] |
| 2610.12822 | Exploits that spread between agents. "Reward Hacking as a Transmissible Strategy in Multi-Agent Coding Systems", https://arxiv.org/abs/2610.12822 | [M] |
| 2605.12474 | Rubrics that fail by omission. "Reward Hacking in Rubric-Based Reinforcement Learning", https://arxiv.org/abs/2605.12474 | [M] |
| 2404.12272 | Criteria drift while grading. "Who Validates the Validators? Aligning LLM-Assisted Evaluation of LLM Outputs with Human Preferences", https://arxiv.org/abs/2404.12272 | [M] qualitative |
| 2410.07137, 2504.18333 | A constant answer, and instructions in the judged text. "Cheating Automatic LLM Benchmarks: Null Models Achieve High Win Rates", https://arxiv.org/abs/2410.07137; "Adversarial Attacks on LLM-as-a-Judge Systems: Insights from Prompt Injections", https://arxiv.org/abs/2504.18333 | [M] |
| 2609.17857, 2611.18616, 2604.23178 | Self-preference, order and style bias of graders. "Who Judges Matters: Measuring Family-Conditioned Preference in LLM-as-Judge Panels", https://arxiv.org/abs/2609.17857; "The Judge Is Not Impartial: Self-Preference in Medical LLM Evaluation", https://arxiv.org/abs/2611.18616; "Judging the Judges: A Systematic Evaluation of Bias Mitigation Strategies in LLM-as-a-Judge Pipelines", https://arxiv.org/abs/2604.23178 | [M] |
| 2504.14716, 2406.12319, 2608.29517 | Pairwise against absolute grading; scales between graders. "Pairwise or Pointwise? Evaluating Feedback Protocols for Bias in LLM-Based Evaluation", https://arxiv.org/abs/2504.14716; "The Comparative Trap: Pairwise Comparisons Amplifies Biased Preferences of LLM Evaluators", https://arxiv.org/abs/2406.12319; "LLM Judges as Raters: A Pre-Registered Audit of Severity, Halo, Reliability, and Version Instability in LLM Essay Scoring on Public Corpora", https://arxiv.org/abs/2608.29517 | [M]; the last has one author |
| 2605.29800, 2609.22512, 2612.11523 | How many independent votes a panel carries. "Nine Judges, Two Effective Votes: Correlated Errors Undermine LLM Evaluation Panels", https://arxiv.org/abs/2605.29800; "Agreement Overstates Evidence: Error Dependence in LLM Judge Consensus", https://arxiv.org/abs/2609.22512; "When Majority Vote Hurts: LLM-Judge Panels Can Trail a Single Judge under Frozen Evaluation Protocols", https://arxiv.org/abs/2612.11523 | [M] |
| 2611.20608, 2606.15474 | A grader that changes with its model version. "Same Papers, Different Verdicts: A Prospective Audit of Version Drift in LLM Peer Review", https://arxiv.org/abs/2611.20608; "Who Drifted: the System or the Judge? Anytime-Valid Attribution in LLM Evaluation Pipelines", https://arxiv.org/abs/2606.15474 | [M] one author each |
| aacl-long.207 | Repeat consistency of graders. "All Verdicts are Not Equal: Rethinking LLM Judge Reliability", https://aclanthology.org/2026.aacl-long.207/ | [M] |
| 2507.00769, 2510.22954 | Graders on existing and on newly generated stories; similar pairs. "LitBench: A Benchmark and Dataset for Reliable Evaluation of Creative Writing", https://arxiv.org/abs/2507.00769; "Artificial Hivemind: The Open-Ended Homogeneity of Language Models (and Beyond)", https://arxiv.org/abs/2510.22954 | [M] |
| 2601.18353, 2506.03310 | Experts and lay readers prefer different things. "Can Good Writing Be Generative? Expert-Level AI Writing Emerges through Fine-Tuning on High-Quality Books", https://arxiv.org/abs/2601.18353; "The Reader is the Metric: How Textual Features and Reader Profiles Explain Conflicting Evaluations of AI Creative Writing", https://arxiv.org/abs/2506.03310 | [M] |
| 2604.18005, 2605.30150, 2509.22641 | Variety in groups of agents; assigned directions; novelty. "Diversity Collapse in Multi-Agent LLM Systems: Structural Coupling and Collective Failure in Open-Ended Idea Generation", https://arxiv.org/abs/2604.18005; "Anchorless Diversification for Parallel LLM Ideation", https://arxiv.org/abs/2605.30150; "Death of the Novel(ty): Beyond n-Gram Novelty as a Metric for Textual Creativity", https://arxiv.org/abs/2509.22641 | [M] |
| 1602.01013, 2503.04446 | How far popularity can be predicted. "Exploring limits to prediction in complex social systems", https://arxiv.org/abs/1602.01013; "SMTPD: A New Benchmark for Temporal Prediction of Social Media Popularity", https://arxiv.org/abs/2503.04446 | [M] |
| 2307.01000, 2606.21745, 2609.30528 | Proxies fitted on past experiments; their weight; surrogates that fail quietly. "Pareto optimal proxy metrics", https://arxiv.org/abs/2307.01000; "Blending Proxy Metrics with a North Star", https://arxiv.org/abs/2606.21745; "When Do Surrogate Metrics Work? A Finite-Sample Comparison Under Realistic Failure Modes", https://arxiv.org/abs/2609.30528 | [MV], [MV], [M] one author |
| 2508.21251 | Two variants reach different audiences. "Characterizing and Minimizing Divergent Delivery in Meta Advertising Experiments", https://arxiv.org/abs/2508.21251 | [MV] co-written with the platform |
| 2510.06105 | Optimising for an audience raises harm. "Moloch's Bargain: Emergent Misalignment When LLMs Compete for Audiences", https://arxiv.org/abs/2510.06105 | [M] simulated audiences |
| evaluator essay | An outside audit of eight self-improving systems, with small experiments. "The Evaluator Dilemma – Does Recursive Self-Improvement Really Improve?", https://people.csail.mit.edu/ychenliu/evaluator-dilemma/ | [M] and [O], two seeds |
| approval study | A vendor's blinded study of permission prompts in its coding tool. "Auto mode is now the default in Claude Code for Pro, Max, Ultra, and Team plans", https://claude.com/blog/auto-mode-default-in-claude-code; "How we built Claude Code auto mode", https://www.anthropic.com/engineering/claude-code-auto-mode | [MV] the vendor was promoting the alternative |
| compiler essay | Agents that verified a compiler. "Formally Verifying a Compiler Using Automated Research", https://www.paradigm.xyz/writing/solidus | [O] one project |
| posting guidelines | What one large platform asks of tools that post for a user; read on 2026-12-24, and terms change. "Content Sharing Guidelines", https://developers.tiktok.com/doc/content-sharing-guidelines | [DOC] |

**Weak spots.** The two closest studies (2607.24300, 2607.12790) are preprints: one uses games with a true score, the other one model family and three seeds. The approval study comes from the vendor of the alternative, on coding commands. No rigorous study was found of an agent that grows a real account. Of platforms' own terms only a few published pages were read, and this file quotes one; a pack that acts on a platform carries that platform's current terms.

## 18. Decisions and tests

| Decision | Where |
|---|---|
| D42, the charter | section 3 |
| D43, the judge is a deliverable | sections 4 and 6.1 |
| D44, no judge without an outside anchor | sections 6.2 and 7.1 |
| D45, one verdict rule, three kinds | section 5 |
| D46, the suite | sections 6.2 and 6.3 |
| D47, working part, audit and lock | sections 7.1 and 7.2 |
| D48, separation by read access and by family | section 7.3 |
| D49, judge issues, the honest exit, new versions | sections 7.4 and 7.5 |
| D50, origins | section 8 |
| D51, a model that grades is an instrument | sections 9.1 to 9.4 |
| D52, variety by process | section 9.5 |
| D53, rungs and relations | section 10 |
| D54, the actuator | sections 11.1 to 11.4 |
| D55, never fake the metric, never promise the outcome | sections 11.5 and 11.6 |
| D56, Goodhart guards as structure | section 12 |
| D57, three fields in M0 | section 13.3 |
| D58, the step user | section 7.3 |
| D43, D46, D48 and D49, narrowed for a goal that is started with `hx` | section 19 |

The acceptance tests are M5-T01 to M5-T22 in [M5](../milestones/M5.md#acceptance-tests); each names the section it checks.

## 19. A goal that is started with `hx` has instruments

Added on 2026-12-26. The sections above stay in force for every other goal. A goal that is started with `hx` has none of what they describe: no plan, suite, lock, audit, verdict or done rule. The owner: "Let's not think of the judge as a judge, but an instrument. The keeper build and instrument, the workers report a result, and the keeper do whatever he wants with that result and with his instrument." Instruments are in [03](03-pack-interface.md#132-instruments), the events in [02](02-data-model.md#142-new-events).

| Decision | Elsewhere | Here | What is lost |
|---|---|---|---|
| D8, D57 | every verdict has an origin and names its lock | a call names the set of the instrument and the version, and what it printed is kept. No lock hash: hx keeps a copy of each set | a proof, outside this Mac, of what was measured with what |
| D9 | closures with a scope, and reopens | none. What was tried is in the tasks, the versions and the keeper's notes | a program that reminds the keeper of a closed way |
| D20 to D23, D45 | one job shape, a null history, fixed looks, a panel, one rule for the verdict | calls of the keeper's programs, whose results hx does not read | hx does not say whether a difference is real. Repeated runs and controls are the keeper's to build |
| D42 | the charter holds what done means, budgets and actions | the charter holds the goal in the owner's words. It is `active`, then `ended` by the owner's `End this, start something new` | limits that a program holds. What is allowed is said in words |
| D43 | legs propose, a program tests, the owner adopts and locks | the keeper builds the instruments, or has a worker build them, and they are in use at once | a second opinion on what the goal means |
| D44, D46 | an anchor from outside, twelve tests, an attack | none | nobody has shown that an instrument tells good from bad |
| D47 | a working part, and an audit that no leg reads | a worker is told of the instruments and can use them, unless the keeper gave out the task without them | work can fit itself to an instrument |
| D48 | who wrote the judge does no work under it, and families are kept apart | the keeper builds the instruments and gives out the work, on any account | the same |
| D49 | a leg files an issue, and the owner rules on it | the worker says it in its last words, and the keeper changes the instrument, or the worker does. Versions are measured again when somebody asks | the record of an issue |

**The reason is the owner's.** They trust the keeper to act for them, and want tools and no rules: what must not happen has no tool, and everything else is the agent's choice, from what the owner says. What takes the place of the lost checks is that the owner sees them: each change of an instrument is shown with the words that came with it and stays in a history, and no result is shown as more than what the instrument printed. This replaces the approval of every version (decision of 2026-12-25).

A goal without an instrument is as good a goal. Then nothing is measured, and the keeper decides by looking, or asks the owner.
