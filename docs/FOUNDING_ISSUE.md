# Founding issue: a measuring service with a small three-family swarm attached

A harness for swarms of coding agents on hard, measurable problems: three flat-rate subscriptions, one scarce and noisy evaluator, discoveries kept private until release.

Appendix: [EVIDENCE.md](EVIDENCE.md) holds the source tables, the per-provider reference (commands, limits, terms), the interfaces in detail, the failure table and the statistics. Sections 1 to 4, 7 and 14 are the first read; the rest is what a builder works from.

## How to read this

- **Labels.** [M] measured by the cited source. [V] vendor documentation or terms. [R] a user report. [F] field notes. [C] our calculation or simulation. [O] our own choice, to be tuned. **To verify in M0** marks what the research could not check. Sources are cited by short title; section 19 gives the URLs.
- **Field notes** are our private record of three days on a ranked GPU benchmark: one team, one problem. Its figures are rounded on purpose and its categories were assigned by hand.
- **Words.** A *unit* is one point of that benchmark's score; a typical real gain was 0.3 to 0.75 units, and 0.3 is about 0.02 % of the score. The *card* or *evaluator* is the one shared GPU. A *job* is one visit to it, about seven minutes. A *question* is the unit of work, a *leg* one fresh agent session, a *pack* everything specific to one problem. `hx` is a placeholder name for our own command.

## 1. Summary

1. We are building a harness that lets a handful of coding agents from three model families (Claude, GPT, Gemini) search for exact improvements to a hard, measurable problem, on three flat-rate subscriptions with no API spend, with one scarce and noisy machine to measure on and rivals who copy whatever is published.
2. The core is a measuring service, not an orchestrator. Plain programs own the machine, the statistics, the memory, the privacy wall and the release. Agents propose, build and ask for measurements; no agent can edit a verdict or argue with one.
3. Agents are short, disposable sessions of the vendors' official, unmodified command-line tools. All state lives in files, so a rate limit, a crash or a vendor's refusal costs one session, and any other family continues from the files alone.
4. It is not another orchestrator because starting agents in parallel is the solved part, and we reuse it. What we found in no existing tool is what limited us in practice: interleaved measurement as a queue primitive, verdicts on statistics fixed in advance, a registry of prices and closures with their reasons, quota pacing across three plans, a privacy class per vendor, and a release rule based on the chance of passing.
5. The first milestone starts no agent, takes about three days and is useful the same evening. The last one makes the harness prove that it beats one restarting agent on the same machine hours, or fall back to that agent.

## 2. The problem, as evidence

### 2.1 What limited us [F]

| Limit | What we recorded | Answer |
|---|---|---|
| Instrument bias | The same binary, started two seconds later, read about 1.8 units higher: six small gains. Our card read one code lineage 2 to 3.5 units above the official machine. About 4 units of gains, from four rounds of work, read about zero officially; by one reader's count the same error ran for two days and five official submissions | D20, D23 |
| Instrument noise | One full run: standard deviation 0.31. Seven byte-identical copies, one job each: 0.23, while our tools printed errors of 0.04 to 0.20. Leads read from one job, from the best of many arms, from short runs and from instrumented builds each steered whole lanes | D20 to D22 |
| Card time | One card shared with other people, about 8 jobs an hour when ours. Single jobs waited over an hour, twice. Another user held it for an evening while a rival took the bar and finished work of ours sat unmeasured. At least 5 jobs were lost to deleted binaries and wrong paths | section 8, D25 |
| Effort | Free ideation: five events, no gain. A blind sweep of several hundred build variants: none. One family of settings was re-tested about 14 times. Four lanes had their answer after 11 to 30 minutes and ran for 1.5 to 3 hours | D9, D12, D15 |
| Closures | Our largest step after the first day reopened an idea closed in writing; its note explains it by a new hardware fact that contradicted the written reason. Another idea was closed on a ceiling reading of +0.08 (standard error 0.20) and came back from a rival's tree hours later at +0.5 | D9, D12 |
| Release | Submitting publishes source and notes. We released at about one chance in nine per run. The first copies, from three teams, were filed about 25 minutes later, six teams had the piece within about an hour and a half, and a rival's tree carrying it took the bar in under two hours. About nine in ten of our late official runs repeated unchanged code; none was promoted | section 11 |
| Coordination | Gains from coordination came from shared files with prices, not from chat. One-job numbers passed around early spread errors. Three briefs carried wrong numbers. One misread telemetry average fed 13 of 28 ideas in one wave | D8, D19, D28 |

Copying is selective: pieces that scored near the top were copied in 14 to 25 minutes, while of 258 published mechanisms 85 were taken up by another team (median 47 minutes) and 173 never were. The threat is to good pieces.

### 2.2 What produced discoveries [F]

- **Accounting, not brainstorming.** 25 of our 30 later pieces came from four kinds of work: accounting for the gap between what must happen and what does (9), logs and traces that contradict an assumption (7), a measured ceiling followed by builders (5), and combination (4). One scheduling fix came from an accounting of memory traffic in trials we had already stored.
- **Several builders on one priced question** found pieces three times. One builder per unrelated idea found none.
- **Lifting a published piece from a rival's tree** reached a first timed job in 11 to 14 minutes and was usually settled in 28 to 40, with 2 to 3 jobs. It keeps us level and never puts us ahead. Of 15 rival claims we re-measured, 2 held at full size and 6 held smaller.

### 2.3 What the literature adds

| Finding | Strength | Source |
|---|---|---|
| Keeping a change because one run looked better accepts 45.8 % of identical candidates; looking after every run still accepts 11.4 % | [M] 480 real runs | [Accept rules] |
| A fixed, hidden, consistent evaluation was worth about as much as eight times the GPUs | [M] | [AIRA2] |
| Fresh chat plus several branches scored 0.71 (normalised) against 0.45 for one long run; a restart-on-stall rule never fired in 15 of 25 runs | [M] 11 tasks | [Fork-and-Flush] |
| A relay of short sessions that inherit only the best code beat one long session; 32 agents matched 16 at twice the spend; four relays against one was not significant | [M] one main task | [Swarm Scaling Laws] |
| One agent restarted over eight fresh sessions beat teams at equal tokens (97.0 % against 93.2 %) | [M] over 1,100 runs | [Paradigm 3] |
| 53 of 123 published wins of a team over a single greedy pass vanish against repeated sampling at equal cost | [M] audit | [PACE audit] |

**Nobody has measured our case:** several agents queueing for one noisy physical instrument, under flat-rate quotas, against rivals. Almost all of the above used exact, cheap scores. Fleet size, the mixing of families and release timing rest on inference, so section 15 makes the harness test them on itself. The constraints bind in this order: instrument error, card minutes, context hygiene, quota windows, secrecy. Agent count is not on the list.

**What this harness will not fix.** The official promotion step was about 6.5 units, some twenty small gains, and gains do not add in full. An instrument makes small gains real and stops waste. It does not find a large idea. That is why questions are ranked by measured size and one lane always works on the largest (D17).

**Evidence against our own choices.** One study cut its experiments from 65 to 34 by letting agents criticise proposals before compute [AutoScientists]. In another, an orchestrator was the largest single gain [DuoDiscover]. Strict accept rules did not beat greedy ones over whole runs, on prompt loops [Winner's curse]. Restarting without branching did worse than one long run on 4 of 11 tasks [Fork-and-Flush]. We still start without reviewers or a manager: the owner wants agents that build and measure, and a design round of ours with as many sceptics as designers closed a large priced lead on paper. A program does the cheap part of criticism, the duplicate and closure checks. E6 tests the rest.

## 3. Goals and non-goals

1. A verdict that is right about as often as it says it is, at the lowest cost in card time. The harness's own score is **confirmed gain per card-hour**.
2. Three model families that contribute independent ideas and build on each other's measured results.
3. Every worker replaceable at any moment, by another family, from files alone.
4. Nothing private reaches a vendor not cleared for it, or the public, without the owner's decision and a computed chance of success.
5. Days of unattended operation in which plan limits, throttles, crashes, host sleep and network loss lose nothing.
6. Any problem with a correctness check and a numeric score plugs in as a pack.
7. Proof that the swarm beats one restarting agent. If it does not, we run the one agent.

**Non-goals.** Manager, reviewer, critic or judge agents; debate, votes or chat between agents. Free-ideation lanes and blind sweeps on mature code. A model client of our own, token extraction, scraping of web apps, account pooling or rotation. Islands, model-judged tournaments and coded tree search in version 1 (the evidence conflicts and comes from cheap, exact evaluators [Simple baselines]). Dozens of agents, a web interface, other people's accounts, problem-specific logic in the core.

## 4. Constraints as design inputs

### 4.1 Three subscriptions, no API spend

| | Claude | ChatGPT | Google |
|---|---|---|---|
| Plan as bought, and today [V] | "20x", now Ultra: ten times the Pro plan's usage per week; no five-hour limit once the account is verified; Fable models capped at half the week | "5x", now Pro 100: a weekly limit only | "20x", AI Ultra: a five-hour refresh up to a weekly limit |
| Official tool | `claude` | `codex` | `agy` (Antigravity; Gemini CLI no longer serves consumer plans) |
| Size, none published | about $2,000 a week at API prices, two user-side measurements (weak) | unknown between about $350 and $1,000 a week | no usable figure |
| What binds first | the week | concurrency: 429s at 2 to 5 streams with quota left [R] | metering; large contexts rejected with quota left [R] |

The mapping of tiers to plan names is the research's assumption, to verify in M0 with the owner. Consequences: plan by the week, since two of the plans have no five-hour limit and a swarm can burn a week in a day; measure our own budget from the first leg; treat a 429 as several different failures (D33). The plans can feed roughly **3 to 6 always-on workers** in all, a calculation from thin data [C]. Claude usage counts half until 2027-01-03, so earlier samples are not used for planning [V].

### 4.2 What the terms say about unattended use [V]

- **Google is explicit.** Permitted: "running the unmodified Antigravity harness through its supported interfaces", including "calling it as a tool or subagent from another harness" and headless mode. Prohibited: its tokens in other software, use as a raw model proxy, pooling entitlements.
- **Anthropic documents the mechanism and leaves the volume undefined.** Its consumer terms bar automated access except by API key "or where we otherwise explicitly permit it". Headless `claude -p`, a token for scripts and parallel agents are documented on a plan sign-in, and its legal page does not restrict "an end user from signing in to the unmodified Claude Code binary with their own Claude subscription". The same page says limits "assume ordinary, individual usage" and may be enforced "without prior notice". We found no definition of "ordinary" and nothing on round-the-clock or multi-session use by one person.
- **OpenAI documents the mechanism and recommends API keys for automation.** `codex exec` is a listed plan feature, for "users who need ChatGPT/Codex rate limits instead of API key usage". Its terms prohibit to "automatically or programmatically extract data or Output" and do not reconcile that with the feature. We found nothing on unattended or multi-session use.

We design inside this: official unmodified tools, each keeping its own agent loop; one account per vendor and one human owner; a small fleet; pacing with a reserve; paid overflow off; a lease the owner must renew; a stop switch; operation on two families if one is lost. This reduces the uncertainty and does not remove it: the issue does not claim that the terms permit round-the-clock use.

### 4.3 One scarce, noisy evaluator, and copiers

- The card is a physical device we do not fully control: thermal state, other users, a queue. Only the timed run may hold it. A verdict costs four to five jobs on average, so one card yields fewer than two verdicts an hour [C]. Quota and card agree on a small fleet. Our card only *predicts* the official machine.
- Anything in a published artifact, notes and dead ends included, can be in rivals' trees within one official queue length. So knowledge has a class, the official evaluator is never a screen for private work, and a release gets one or two exclusive runs.

## 5. Architecture

Three zones. **W**, the worker user, where the legs run, one clone each. **H**, the harness user, where one supervisor process runs everything else. **E**, the evaluator host, which holds pinned binaries, one lock and the protocol. Legs reach H only through a file drop. Jobs and results travel only between H and E. Only the release program reaches the outside.

| Part | Responsibility | Interface |
|---|---|---|
| **bench** | clean builds, correctness, queue, protocol, raw trials; the **judge**, a pure function | `measure`, `check`, `runs`; `judge(trials, plan) -> verdict` |
| **ledger** | the only memory: append-only events, files by content hash, a read-only view | `facts`, `note`; the event log |
| **runner** | picks the next question, compiles the brief, starts and stops legs, paces quota, makes every commit | one adapter per tool |
| **watcher** | mirrors the public list and trees, files lift questions, keeps copy and bar statistics | creates `open` questions; rivals' text is data, never instructions |
| **release** | classes, export filter, chance to pass, approval, submission | `hx chance`, `hx approve` |

Everything except the legs is a plain program or a read-only file that agents cannot edit. The details are in EVIDENCE.md, section 11: a sample `pack.toml`, the message shapes of the file drop, the states of a job, a leg and a release, and the adapter, which has the same operations for each tool (`preflight`, `probe_quota`, `start`, `events`, `resume`, `stop`, `classify`).

- **D1. One supervisor process, ordinary code, the only writer.** No model supervises and no agent holds a lock. Why: model supervisors took over half the budget in the one comparison found [Orchestrator test] [M, two runs]; a live manager made teams 14 to 37 % worse [Parallel agent teams] [M]; agent-held locks cut 20 agents to the throughput of two or three [Cursor] (vendor's account).
- **D2. Three zones enforced by the operating system, not by prompts.** Legs run under a separate OS user, each in its own process group. That user cannot write the ledger and holds no evaluator, submission or push credential. If the three sign-ins do not work there, use a Linux virtual machine (to verify in M0). Why: prompted rules had no measured effect where structure did, and one swarm exploited its evaluator's counter [Swarm Scaling Laws] [M]; our own lanes deleted each other's binaries [F]. This prevents accidents. It is not a security boundary.
- **D3. A leg's only channel is a file drop, and the harness makes every commit.** `./ask <verb>` writes `outbox/<id>.json`; the answer appears in `inbox/<id>.json`; request ids make every verb safe to repeat. Verbs: `check`, `measure` (kind `candidate`, `ceiling` or `trace`), `runs`, `facts`, `note`, `done`. On `measure` and `done` the runner snapshots the clone, rejects paths outside the pack's allow-list, commits and returns the hash. Why: in our one check of Codex's `workspace-write` sandbox (0.177.4, no model call), local sockets were refused and `git commit` failed, while writing a file worked. Repeat through `codex exec` and `agy` in M0.
- **D4. Jobs travel to the evaluator host; sign-ins never do.** Why: OpenAI warns against sharing one sign-in file across concurrent jobs or machines [V].
- **D5. Each leg works in a local clone without remotes, not a linked worktree.** Why: linked worktrees share branch names, stashes and locks; in one vendor's report 18 of 30 agents chose the same branch name [Anthropic multi-agent]. [O]
- **D6. The core knows no problem.** A pack is a `pack.toml` and four executables: `build`, `check`, `run` (prints one JSON trial: score, set-up time, path taken, counters) and `official` (read the bar, the step and the public list; submit; wait). It lists the editable paths, what each step needs (`none`, `toolchain`, `any_gpu` or `evaluator`: an exactness check on a GPU solver needs a GPU, and a different GPU model may prove exactness but never price), the protocol constants, standing counters, the instrument's known blind spots, the export allow-list and the smallest gain worth keeping. The repository ships a **toy pack**, a CPU program with synthetic noise and planted gains, so every test runs without a GPU and nothing of the first benchmark can hide in the core.

## 6. Data model

`events.jsonl` (append-only) and a blob store (files named by SHA-256) are the truth. SQLite is a view: append the event, then update the view; rebuild it on any mismatch. Source lives in git, with one private remote pushed only by the harness. The harness stamps every time; agents never do. The harness repository is public and holds no problem data; each pack and its ledger live in a private repository.

| Record | Main fields | Written by |
|---|---|---|
| `question` | kind (`account`, `build`, `lift`, `combine`), pool, price, target, class, card allowance, state, origin | runner, owner |
| `leg` | question, family, model, tool version, base commit, brief hash, start, end, end class, tokens by type, quota before and after | runner |
| `job` | arms by hash (base, copy, candidate), order, `evaluator_id`, protocol version, wait, time the card was held, foreign processes seen, fault | bench |
| `trial` | raw score, process age at start, set-up time, code path taken, clock, power and temperature series, counters by phase | bench |
| `claim` | kind (`price`, `closure`, `fact`, `card`, `note`), statement, **origin** (`measured`, `derived`, `read`, `guessed`), evidence ids, base, scope, class. A price adds the resource removed, jobs and standard error. A closure adds the exact form tested, the killing reason and what it depends on | legs; only bench writes `measured` |
| `quota_sample` | provider, window, used fraction, reset time, source | runner |
| later | `public_item` (tree, pieces, official scores with the conditions of each run, first copy seen); `calibration` (lineage, evaluator, local and official mean, offset, error); `release` (tree hash, export report, chance, approval, state, result) | watcher, bench, release |

Verdicts are computed from `trial` by the judge and stored with their plan and protocol version. A new protocol version starts a new null history and re-confirms the champion. Each leg leaves `brief.md`, `result.json` (question, answer `decisive` / `partial` / `blocked`, the commit, evidence ids, up to three cards, surprises, what is unfinished), a normalised event stream, and the raw vendor stream, kept for audit and never passed on.

- **D7. Any worker can be replaced from files alone.** A successor of any family receives the recompiled brief, the diff of the last snapshot against the base, and the question's verdicts. Why: limits and crashes will end sessions [V]; workers that could read all history and all code ended 224 cycles worse [Stateless Language Agents] [M, one run].
- **D8. A claim carries its origin, and only the bench writes `measured`.** Repetition never upgrades an origin. Why: an uncontested false claim in shared memory was repeated in 97 to 99 % of probes, and filtering by type of source was the best defence [Epistemic admission] [M].
- **D9. A closure names the exact form tested, the base, the reason it failed and its scope.** "Did not build", `stopped` and `unresolved` close nothing. When a new fact touches a closure's reason, the scheduler files a reopen. Why: by our own notes this is how our largest later gain arrived, and a closure without it is how we lost another [F].
- **D10. Every trial is kept and can be queried without the card** (`./ask runs`). Why: the lead for one of our best late pieces sat in 44 stored trials [F].
- **D11. Prices expire with the base.** On a base change every price is marked stale and is measured again before it justifies a new build. Why: prices we re-checked after a few base changes were out of date [F].

## 7. The life of a unit of work

| Step | What happens | Who decides | Card |
|---|---|---|---|
| 1. Question | An account leg compares what the code must do with what stored trials show (a table *must / does / excess / owner*); or the watcher files a public piece; or a new fact touches a closure; or the owner files one | program: duplicate and closure check | none |
| 2. Price | For a long build: a **ceiling arm**, a deliberately wrong-output build that removes a cost, or an exact arm that **adds** a known cost | bench | 2 jobs |
| 3. Order | The rules below | scheduler | none |
| 4. Build | Legs of different families work blind on one question, each patch behind its own switch | each agent chooses its method | none |
| 5. Check | Snapshot, commit, clean build, exactness, switch-off equals base; a piece with a fallback path is run once forced on | bench | outside the lock, unless the pack says otherwise |
| 6. Measure | The verdict rule (D22). A positive but unproven piece joins the provisional stack | judge | 2 to 8 jobs |
| 7. Stack | The stack is raced against the last confirmed base on fresh jobs. Accepted, it becomes the base for every leg and stays private | judge | 2 to 8 jobs |
| 8. Release | Section 11 | the owner | - |

There is no integrator stage, review stage or report beyond `result.json`: our rounds with those stages ran one base behind the field [F].

**Scheduling rules, applied in order by a program:**

1. A new public piece with a stated mechanism: a `lift` within 30 minutes.
2. A new base: port the stack, mark prices stale, run the pack's standing counters, and start one `account` leg on its stored trials before any build leg.
3. A new fact touches a closure's reason: a `build` leg with that closure attached, starting with one probe.
4. Two kept pieces not yet stacked, or two cards on one pool: a `combine`.
5. A priced question: two builders from different families; from a measured ceiling of 3 units, every free leg [O].
6. Fewer than three priced questions open: an `account` leg on the least recently examined subsystem.

Questions are ranked by `measured ceiling x capture ratio / expected card minutes`, the ratio learned from the ledger. The owner can pin. A kind is a brief template in a text file, not code.

- **D12. Price first when the build is expensive, and know what a price covers.** If the exact form would take more than about an hour, measure its ceiling first. If the patch takes minutes, time the patch: it is its own price. Lifts and take-outs need none. A ceiling bounds only the resource its arm removed: a low reading lowers priority and closes "removing this resource, by this arm, on this base", never the idea. Removed data is refilled with random bytes and the arm is repeated in a second job, because zeroed data and a thermal step each faked a ceiling. Why: three lanes built expensive exact forms worth nothing; our best late piece took 2 minutes from cause to patch; one ceiling read +0.08, we closed the idea, and a rival's exact form read +0.5 on our own card [F].
- **D13. A lead is dropped on a measurement, never on an opinion.** No reviewer role: every leg builds or measures. Why: asked to explain and propose a fix, one older model's rejection of correct code rose from 26 % to 73 %, though a newer one barely moved [Reviewers] [M]; our own reviewers closed leads on paper [F]. Section 2.3 gives the other side.
- **D14. Confirm stacks, not every small piece.** Four real gains of 0.3 confirm at the first look; one alone takes four to five jobs [C]. A stack that reads under half the sum of its parts is re-run with one piece removed at a time. Why: pieces that summed to 1.15 read 0.73 together, and one piece read +1.3 alone and nothing inside the stack [F].
- **D15. A leg ends at the first verdict that answers its question, or at a hard ceiling** (90 minutes of agent time to start with [O]). `measure` answers at once with a job id. A leg with nothing else to do calls `done` with `state: waiting` and exits; the runner resumes it with the verdict if its context is still small, or starts a fresh leg from files. A parked leg holds no provider slot and its clock stops. Why: stall rules never fired in 15 of 25 runs [Fork-and-Flush] [M]; our lanes ran hours past their answer and waited over an hour for one job [F].
- **D16. After three legs on one question and design without a kept gain, the next leg must change the design, the family or the question.** Why: the chance that the next leg improves the best fell from 61 % to 13 % after three failed legs [Swarm Scaling Laws data] [M].
- **D17. One lane always works on the largest measured pool,** with an aggressive numeric target and no method, judged after four legs and not after its first slow result. Why: small pieces alone do not reach the bar, and ideation without a measurement gave nothing [F]; a polished design can hide a better one [Swarm Scaling Laws] [M]. This lane is where bolder combinations belong.
- **D18. The champion is the best public tree plus our confirmed private stack, kept as separate switchable patches.** When a better public tree appears, the stack is ported patch by patch, checked and measured whole; single pieces only if it disappoints. Why: our base changed four times in about 22 hours, and one piece fell from 1.3 to 0.33 units across three bases [F].
- **D19. A fact that three open questions rest on gets one independent probe before a fourth starts.** Why: the misread telemetry average; an origin of `measured` would not have caught it [F].

**Coarse and fine regimes.** While typical effects exceed about ten times the noise, skip this machinery: plain relays, direct measurement, parameter search. Switch to the rules above when kept gains fall below about three times the noise [O]. On our first day, with effects of 2 to 16 %, parameter search paid well; on mature code it stopped [F].

## 8. The measuring service

**Queue.** Legs submit a commit, never a path. The service builds in a clean tree with release flags, hashes the whole output, stores its own copy and runs that copy. Priorities, highest first:

1. the instrument's own checks, calibration after a change of lineage, release confirmation;
2. later looks of a candidate in progress, and stack confirmation;
3. lifts;
4. ceiling arms and traces (a trace never enters a verdict);
5. first looks;
6. when idle: null races, panel refresh, a daily race of the whole stack against the last independently confirmed one.

A waiting job gains one level per hour. Each leg has an allowance (three jobs of its own asking before a verdict, one queued at a time; the later looks of D22 are scheduled by the service and do not count [O]): in one public dataset one model asked for about 1 evaluation per worker-hour and another for 16 [Swarm Scaling Laws data]. Only the timed run holds the lock: with builds inside it, one team's GPUs were 13 % busy [CompoundingKernel] [M]. Unknown processes on the device count as busy: wait, record, never compete, never kill. Where a batch scheduler already guards the card, it is the lock; we submit one job at a time and cancel only our own.

- **D20. One job shape:** the base, a **byte-identical copy of the base under another name**, and one candidate, in palindromic order after an uncounted lead-in run. Every trial is a fresh process, full length, release build, with the same process age when timing starts and a gated start temperature. A candidate reports the path it took; a silent fallback voids the job. The mean is recorded, never the best run. Why: each rule answers a false signal on our record; half-length runs had a spread of 0.90 against 0.31, and six arms in one job tripled the error [F].
- **D21. The error bar comes from the running history of copy-minus-base, never from the spread inside one job, and the copy never voids a job by itself.** A job is void only for a recorded fault: foreign process, failed temperature gate, fallback path, missing trial, unequal process age. Acceptances freeze, with an alert, when the last ten copies average more than two standard errors from zero or spread more than 1.5 times the planned value. Why: our printed errors were several times too small, and our notes disagree on whether a hidden per-job error exists; the copy settles it for free and keeps settling it [F].
- **D22. The unit of evidence is the job, and looks are fixed in advance: after 2, 4 and 8 jobs.** The base and its copy are pooled as the control. `accepted`: the mean is at least 2.0 standard errors above zero. `worse`: at least 2.0 below. `stopped`: at or below zero at an early look; it frees the card and closes nothing. After 8 jobs: `level` if the interval excludes the pack's smallest useful gain, `unresolved` if not. `rider`: exact, not `worse`, and acting on a listed blind spot of this instrument; it earns no credit in the chance to pass and is carried in the next release if the stack loses nothing with it. Only `level` and `worse` can support a closure.

Planning figures [C], normal noise, to be replaced by the service's own table in M0:

| True gain | Per-job error 0.25 (planning value): accepted, mean jobs | Per-job error 0.36 (pessimistic): accepted, mean jobs |
|---|---|---|
| 0 | 5 %, 4.3 | 5 %, 4.3 |
| 0.3 | 90 %, 4.2 | 66 %, 5.1 |
| 0.6 | over 99 %, 2.2 | 99 %, 3.0 |

The planning value rounds up the 0.23 of section 2.1, which seven copies fix only to within about 30 % (one standard error). If the service assumed 0.25 and the truth were 0.36, false accepts would rise from 5 % to about 15 %. Selection is not evidence: the best of 15 worthless candidates shows about +0.4 after one job [C], so a candidate picked as the best of several is measured again on fresh jobs.

- **D23. Calibration panel.** Public trees with several known official scores are timed on our card, at least two per code lineage: in full when the lineage changes, one job against the parent otherwise. The output is an offset per lineage and per evaluator with its uncertainty, and a running table of local prediction against official result. Until a lineage is calibrated, the card may reject a clear loss there; it may not compare lineages or feed a release. Why: this was our most expensive error, and the panel was proposed during the three days and is not recorded as run [F].
- **D24. Cheap proxies (simulators, counters, other GPU models) may find questions and prove exactness. They never price a small gain.** Why: the closest published proxy method ignores differences under 1 % [DuoDiscover]; our gains are about forty times smaller. A counter that does not move as predicted never blocks a measurement: the claim is stored as `mechanism unknown` and nobody builds on the explanation until a log confirms it. One of our real gains had the wrong stated mechanism [F].
- **D25. Every job carries an `evaluator_id`, and the owner decides in advance whether a rented card of the same model may be used, with a spending limit.** When the main card is taken, the service alerts at once, offers the pre-approved card (calibrated by the same panel beforehand), and otherwise freezes releases that need a new measurement and moves legs to stored trials. Why: our card vanished for an evening at the decisive moment [F]; most rival teams with lasting pieces report a rented or private card (their claim).

## 9. Three model families

| | Work | Class | Sessions: start, ceiling |
|---|---|---|---|
| Claude | long builds, combines, the largest-pool lane; Fable models for a few hard legs only | `private` | 1, up to 4 |
| GPT (Codex) | deep serial builds, accounts, traces | `private` | 1, up to 2 |
| Gemini (Antigravity) | accounts of public trees and data; lifts of published pieces onto the best **public** tree; short contexts. It hands back an exact patch and receives no private price; a program ports the patch onto our stack and measures it there | `open` | 1, up to 2 once two processes are shown to stay apart |

- **D26. Apart first, then cards, then combine; the machine settles disagreements.** On a question, legs of different families get the same brief and none of each other's work. A card (mechanism, origin, the count behind it, the cheapest test that would settle it) is written at the end of a leg and stays embargoed until the judge has ruled. When two cards touch one pool, a fresh leg, of a third family where the class allows, receives both patches and must measure the pair. No debate, no vote. Why: variety collapsed one round after families read each other's solutions [Interaction Tax] [M]; two models that are both wrong gave the same wrong answer 60 % of the time on one dataset, so agreement is weak evidence [Correlated errors] [M]; combination was our largest source of gain after the first day, most of it one piece [F]. We found no study showing a mixed team beating the best single family on work like this. Mixing is a bet, and E4 tests it.
- **D27. Roles follow quota and privacy first, then measured yield.** The ledger records confirmed gain per percent of weekly quota and per card job, by family and kind, and the scheduler shifts work accordingly. The fleet starts with one leg (M1), then one per family with at most two allowed to request the card. Add a leg when the queue is empty, priced questions wait and quota is on pace; remove one when the median wait passes 30 minutes [O]. Why: quota feeds 3 to 6 workers and the card under two verdicts an hour [C]; one GPT session at $30 scored about what Claude relays needed $400 for, so no role is fixed by reputation [Swarm Scaling Laws data] [M, n = 4].
- **D28. Briefs are compiled by a program: a question and a numeric target, no method, the forms already closed or claimed, at most one page of measured facts, every number with its record id.** The template says: "This pool was measured at X. Assume an exact form exists; your job is to find it, build it and measure it. Partial captures count." It never states as fact something we have not measured. Conviction follows a price. Why: a numeric target was worth about as much as the reset in one comparison [Swarm Scaling Laws data] [M, small n]; naming the dominant approach and forbidding it worked where "be creative" did nothing [Autonomous research] [M]; our briefs that asked for an account, with a deadline and no solution named, produced, while a score as slogan, a suggested fix or conviction without a price did not, as far as the lane notes show (most briefs were not kept) [F]. Whether the fact page helps is E3.
- **D29. Who is working on what is visible to every leg; what they found is not, until a verdict.** Why: without peer status two agents were slower than one [DeLM] [M].

**What agents may say to each other:** nothing directly. No chat, no mailbox, no shared scratch directory. A leg posts with `./ask note` (stored as `guessed` or `derived`) and reads with `./ask facts <topic>`, filtered by class and base. An idea is welcome as a card and becomes work when an account or a price backs it. A disagreement becomes the cheapest experiment that separates the two views.

**A refusal by a model's safeguards** is shown to the owner, who may reassign the question. It is never rephrased automatically. Two of our prompts were stopped by one model and rerun on another [F].

## 10. Quota: budgeting, detection, waiting

Legs are started with `claude -p --output-format stream-json --verbose`, `codex exec --json --sandbox workspace-write` and `agy -p --output-format stream-json`. Quota is read from the `system/api_retry` events of the Claude stream (with the retry watchdog on; its other sources are to verify in M0), from `account/rateLimits/read` on `codex app-server` between legs, and from `agy usage --json`. Flags, limit texts, fields and traps per tool are in EVIDENCE.md, section 4. They were read in documentation and help output (versions 2.1.358, 0.177.4, 1.6.3), not run; `hx doctor` checks them.

- **D30. Spawn the official, unmodified binary directly, with an allow-listed environment and explicit permission flags, and refuse to start if money could be spent.** Never `claude --bare`: it cannot use the plan and is announced as the future default for `-p`. Preflight checks that no API-key variable reaches a leg, since one silently bills an API account, and that the owner has attested that paid overflow is off at all three vendors [V]. The plans appear to include claimable monthly API credits, about $400 in all (OpenAI's do not cover Codex; Google's figure comes from a developer's blog). The design assumes zero.
- **D31. An exit code or a "success" field is never proof of work.** A leg counts only if its `result.json` validates and its commit exists. Why: a rate-limited Claude run can report `subtype: "success"` with `is_error: true`, and `agy` exits 0 after a denied tool call [V].
- **D32. Pace against every window.** For a window opened at `s` and resetting at `r`, a provider may start a leg only while `used(t) <= (1 - q) * (t - s) / (r - s) + b`, with a reserve `q` of 0.2 for release days and the owner's own use and a burst `b` of 0.05 [O]. The first ten legs of a kind also carry a cap in quota points. Quota is sampled around every leg and the cost of a point re-derived weekly. Why: "a single burst of heavy activity, such as a large workflow fanout, can exhaust the weekly allowance" [V]; no size is published, and two measurements of one plan differ 5.6x.
- **D33. The harness owns the wait, and classifies before retrying.** Plan limit: the leg ends, that provider is closed until the reported reset plus jitter, and the question moves to another family its class allows. Throttle with quota left: back off for minutes, halve that provider's sessions, do not resend at once. Context too large: a fresh, smaller leg. The other classes are in EVIDENCE.md, section 5. For Claude, the retry watchdog with a short maximum wait lets brief throttles pass and long waits fail at once. Why: all three vendors return 429-like errors that are not quota [V, R]; headless workflows fail instead of pausing [V]; a session asleep for hours holds a claim and a stale context [O].
- **D34. Pin tool versions, run `hx doctor` at every start and after any version change, and cap each tool's own fan-out.** Subagents count as sessions. Why: all three vendors changed plans or limits this autumn, and "running ten agents in parallel uses quota roughly ten times as fast as running one" [V].

## 11. Privacy wall and release controller

**Classes.** Every question, claim and candidate has one, and anything derived takes the strictest class of its sources.

| Class | Who may see it |
|---|---|
| `open` | any family. Only the public source itself |
| `private` | families the owner has cleared, with a dated attestation that the training switch is off. Our champion, every price, every dead end |
| `sealed` | only the family that found it |

- **D35. Every measurement we make is `private`, including measurements of public trees.** Why: every timing of a public tree that we printed in a note was an insight handed over [F].
- **D36. Google starts as `open` only.** Why: its terms say staff "may access, view, review and use Interactions. Please don't submit confidential information", and we found no official text saying that the setting, once off, means no training [V]. Claude and ChatGPT each document a switch that covers their coding tool. No leg, and no owner session that touched private work, sends feedback or rates an answer: both can release a conversation [V]. Private legs run with web search off (how, per tool, to verify in M0).
- **D37. Only the release program holds submission and push credentials; it exports from an allow-list and fails closed.** Public notes come from a template with no prices, dead ends or method. They credit every lifted piece, and every changed line is read against the contest's rules, with the reader and the lines read recorded. Why: our largest leak was our own public notes [F].
- **D38. The official evaluator is never a screen for private work.** Why: screening there published each piece as it was tried [F].

**The chance to pass.** `P(one run passes) = (1 - b) * Phi((m - bar) / sqrt(s_official^2 + s_offset^2 + s_local^2))`.

- `m` is the official mean of a public parent plus our measured difference to it, the method that predicted, correctly, that our own release would probably fall short [F].
- `b` is the share of official runs that read far low, about one in ten on our record.
- The bar and the promotion step are read live: a local file once disagreed with the live rule by a factor of two [F].
- The controller logs the conditions of every official run (time, what ran before it, published telemetry) and compares like with like before it uses a spread.

With an official spread of 0.55 and one run in ten far low, an 80 % chance in one run needs a margin over the bar of +0.7 if the offset is known exactly, +0.9 if it is uncertain by 0.5, and +1.4 if by 1.0 [C].

- **D39. Release rule.** The controller computes `P_now`, the chance that our exclusive runs pass (one or two, as the watcher measures from past copies); `h`, the chance per hour that the field passes the bar without our pieces; and `P_later`, the chance expected after the work already queued, each private piece discounted by the value it lost on past base changes. It recommends a release when `P_now` is at least 80 %, or when `P_now` is at least 50 % and exceeds `P_later x (1 - h)^hours`. Below 50 % it never does. Why: at about one chance in nine we gave the field a piece that the winning tree then carried [F]; by a crude fit to that day's public runs, the field's own chance of passing had already risen from about 2 % to about 11 % an hour, so waiting was no longer free [C]. One release; both thresholds are starting values.
- **D40. The owner approves one tree hash, with an expiry and optionally a condition** ("if the chance is at least 85 % before 08:00"). A standing rule for any future tree exists and is off by default.
- **D41. A release needs a staged second run, a prepared port of the remaining private pieces, and the owner or an armed approval available for the next two hours.** Why: we once published a new piece and then lost the network for hours while the field built on it [F].

**Execution.** The controller stages in advance, reads the queue from the public list and never probes by submitting (a probing loop cost us a run to a rate limit [F]), respects the limits on runs in flight and on call rate, and on a lost reply searches the public list for the tree hash before any retry. It refuses a repeat of a tree whose chance is below the threshold; a released tree is redrawn at once while no copy has been scored. Afterwards, what was shown becomes `open`, and prediction, result and copies are logged. When the bar moves, the controller prints the distance, the confirmed stack and the open pools by measured size; if the pools sum to less than the distance it says so, and the largest-pool lane switches to a structural rewrite.

## 12. The owner's controls

| Command | Effect |
|---|---|
| `hx status` | one screen from the ledger alone: champion, stack, each private piece with its last value and base, chance to pass, open pools by size, card use, quota per vendor, what needs a decision |
| `hx measure`, `hx chance` | measure a commit, or print a tree's chance, from any terminal (from M0) |
| `hx pin`, `hx drop`, `hx ask`, `hx reopen` | reorder, close, file or reopen a question |
| `hx pause`, `hx drain`, `hx stop` | no new legs; finish current legs; end everything within 30 seconds, state safe. A `STOP` file does the same |
| `hx lease 24h` | legs start only under a live lease |
| `hx class`, `hx attest` | lower a class; record that a privacy or overflow switch was checked, with the date |
| `hx approve` | D40 |

**Without asking**, the harness may build, check, measure, start legs inside pace and lease, wait out limits, move work between families, lift public pieces privately, and close or reopen questions by rule. **Never without the owner:** submit, push, spend money, use the reserve, lower a class, clear a vendor, change the protocol, the judge or a pack.

One push channel carries alerts. A heartbeat at a fixed hour is checked from outside the supervisor, since a dead supervisor cannot report itself. A generated morning view lists verdicts, closures with reasons, open pools, confirmed gain per card-hour, card hours worked and lost, quota used, null-arm health, and local prediction against official result.

## 13. Reuse instead of build

- **The three official tools, unmodified,** for the agent loop, tools, sandbox, resume and schema-checked output. Nothing else runs a model.
- **git, SQLite, the OS service manager** for restarts, and one table with one lock file for the queue. A queue daemon adds nothing, because interleaving must be ours.
- **Our own scripts: port, do not rewrite.** The timing script (fresh processes, palindromic blocks and a temperature gate already), the release loop that blocks on a verdict instead of probing, the public-list watcher.
- **Ideas, not code:** [nanoclimb] (state on the host, clean copies, numeric targets; not its code, which promotes on single scores and copies sign-in credentials into worker homes); the claim, heartbeat, reclaim and circuit-breaker pattern of a durable board; a noise-floor rule; stripping API keys and blocking paid overage.
- **Not adopted:** mixed-family runners that take a vendor token from the keyring or parse terminal screens; neither of the two most complete ones documents quota routing. Open agent tools that put a plan sign-in behind their own loop. Check licences before copying code: some tools carry riders against named vendors. The tools surveyed are in EVIDENCE.md, section 8.
- **Not built until shown to pay:** a stateless adviser (E6); more than about six legs (when priced questions wait beside an idle card for a full day); tested proxies per target (a coarse-regime problem or a rewrite); a private lane on API credits (if the owner claims them).

## 14. Milestones

`hx test mN` runs each milestone's tests; each exits 0 or 1. The three days of M0 are a budget: what does not fit moves on. Later milestones are ordered, not dated; M0 will show the pace.

### M0. The instrument (budget: three days; no agent is started)

Contents: fixtures; the ported timing script; queue and lock; pinned binaries; judge; ledger with the first six tables of section 6 plus `calibration`; toy pack; `hx measure` and `hx chance`. The language is the builder's choice. First task, whatever else is decided: **export stored trials, null runs and the public submission list to `fixtures/` in the private pack repository, with a loader.** Much of that record sits in a temporary folder.

1. **Null.** At least 10 real jobs of base against copy (20 when the card is free; until then verdicts print `spread provisional`). Resampled into 1,000 worthless candidates, the judge accepts at most 7 %. Per-round and per-job spreads are printed beside the planning value.
2. **Start-up trap.** A copy with two extra seconds of set-up is never `accepted`.
3. **Planted gains** (toy). 1,000 candidates each at 0, 0.3, 0.6 and 1.2 are accepted at the rates the judge's own simulation predicts, within 5 points. An early `stopped` creates no closure.
4. **Sensitivity.** A build slowed by a known amount near 1 unit is called `worse`.
5. **Exactness.** A build wrong in one output, the last included, is never timed as a candidate. A ceiling build can never enter a stack or a release.
6. **Pinning.** Deleting the clone or replacing the binary after submission changes nothing. A commit touching a path outside the editable list is refused before queueing.
7. **Crash.** `kill -9` during build, run and commit. On restart each job is looked up by id on the evaluator host: adopted if running, collected if finished, resubmitted only if absent. No partial trial enters a verdict.
8. **Rebuild.** Delete SQLite, rebuild from events: identical verdicts.
9. **Foreign process.** With a mock unknown process on the device, the service waits and records it.
10. **Backtest.** Every pair of byte-identical arms in the stored trials is replayed through the judge: at most 5 % accepted. May open M1.
11. **Panel, first version.** Two public trees from each of two lineages, two jobs each, give an offset per lineage with its uncertainty; `hx chance <tree>` prints a chance from it and the live bar.

**`hx doctor`** runs beside M0 and blocks M1. For each tool: sign-in works under the worker user; a schema-valid result comes back; a used fraction and a future reset time are read for every window; a denied tool call is detected; no API-key variable is present; the file drop works inside the sandbox. It records a yes or no for every item marked "to verify in M0" (EVIDENCE.md, section 6).

### M1. One night (one Claude relay)

Contents: file drop; harness commits; Claude adapter; parking; pacing; lease and stop file; alert and heartbeat; the `account` and `build` templates; `import`, which turns old notes into price and closure records with their source line and the origin `read`, never `measured`.

- Every row of the first-night table (EVIDENCE.md, section 5) that needs neither a second family (M2) nor the release program (M3) passes on the toy pack, with a stub tool that replays recorded vendor streams: a plan limit with and without a reset time; supervisor kill and host reboot; host sleep; the card held by someone else for 90 minutes (the leg parks, uses no quota, and closes its question after the verdict); a silent session; a question that fails twice; a full disk; a missed heartbeat noticed from outside.
- A verdict on a leg's question stops the leg within five minutes. `hx stop` ends all sessions within 30 seconds and the ledger passes its consistency check.
- With an API-key variable set, without a lease, or over pace, no leg starts.
- Every number in a compiled brief resolves to a record id. An imported record without a source line is dropped.
- Then **one real 12-hour night with one Claude relay**: at least one closed question, no human input, nothing lost. Nothing runs unattended on a real plan before the limit tests pass. This relay is also the control arm of E2.

### M2. Three families

Contents: Codex and Antigravity adapters; classes; blind pairs; cards; watcher; the `lift` and `combine` templates.

- Every limit and throttle text, a soft-denied `agy` run and a Claude result with `is_error: true` map to the right class, from fixtures.
- A leg killed at a random moment is finished from files by **another family**, for every pair its class allows.
- Over 1,000 random schedules, no brief above a vendor's clearance is dispatched. A blind builder cannot read a sibling's card before the verdict.
- Two concurrent `agy` processes never share a conversation in 20 trials, or that adapter stays at one.
- A new item in a public-list fixture becomes a `lift` question within 5 minutes and a timed job within 30 when the card is free.
- A new fact reopens the closure that depends on it, and no other. On a base change the stack is ported and measured whole without human action, and a build citing a stale price is refused.
- 48 hours with the supervisor killed three times, the host suspended twice, the network cut for 20 minutes and the evaluator unreachable for an hour: no lost question, no doubled claim, no orphan job, a continuous quota record, no API billing.

### M3. Release

Until here the owner releases by hand with the existing scripts.

- Leaving one public tree out of the panel, its official mean falls inside the predicted 90 % interval in at least 4 of 5 cases. The panel must hold at least five trees by then; M0 starts with four.
- Replaying the recorded public history of the first problem, the controller refuses the release we made, refuses repeats of unchanged trees below the threshold, never submits without an approval bound to that tree hash or while a run is in flight, and never exceeds the call limit.
- Canary strings planted in private claims, notes and paths never appear in an export, and the export fails closed.
- A mock official server that accepts and then drops the reply leads to `unknown` and a search of the public list, not a second submission. A changed bar or step on the mock server is picked up.

### M4. Proof

Run the experiments of section 15 and remove every component that does not earn its place. A second pack, a deterministic simulated-machine task of the kind used in the relay studies, runs with no change to the core.

## 15. First experiments, on the harness itself

Size and decision rule are written to the ledger before each starts. Arms run in the same period and share the queue equally, so drift hits both.

| | Question | Design | Decides |
|---|---|---|---|
| **E0** | How noisy and how biased is the instrument? | M0 tests 1 and 2, then every job's copy | every constant of section 8 |
| **E1** | Which family yields most here? | the same priced questions to each family the class allows | routing (D27) and the control family of E2: confirmed gain per percent of weekly quota and per card job |
| **E2** | Does the swarm beat one restarting agent? | below | whether the swarm is the default mode |
| **E3** | A page of measured facts, or clean code only? | same questions, legs assigned at random | keep the page if confirmed gain per card job is no worse; no study compared the two on real hardware |
| **E4** | Do two families beat two sessions of one? | same questions, pairs assigned at random | the mixing bet of D26: confirmed gain, number of distinct mechanisms |
| **E5** | Does pricing first pay? | accounts and prices first, against builders sent straight to the champion | the default of D12 |
| **E6** | Does a stateless adviser improve the ranking? | rules only, against rules plus one fresh call per scheduling round | it helped in all four comparisons of one study, at under 1 % of tokens [Stateless Language Agents] |

**E2 in full.** The control is one relay on the family that yielded most in E1. Three blocks of 24 hours. Both sides start from the same champion with separate ledgers and own alternate card slots; a side with nothing to measure gives its slot to a null run, and unused slots are reported. Quota used is reported for both. At the end of a block the two trees are raced for up to 8 jobs under the normal verdict rule: a win is an `accepted` verdict, anything else is a tie. The swarm must win at least two blocks and lose none. Otherwise the relay becomes the default, because it costs less quota. Three blocks can show a large advantage, not a small one.

A rough starting point to beat: our last two working windows used about 61 card jobs for one private piece of +0.5, about 0.07 units per card-hour (job counts are one reader's count) [F].

## 16. Risks

| Risk | Response |
|---|---|
| A vendor restricts or suspends unattended use; the terms are silent or restrictive at two of three (section 4.2) | small fleet, unmodified tools, lease, reserve, stop switch, any family replaceable. If a vendor says no, its adapter is removed. The residual risk is the owner's |
| Limits and tool behaviour change | thin adapters, pinned versions, `hx doctor` at every start, budgets re-derived weekly |
| The card is taken by other users | work on stored trials; hours lost are logged; D25 |
| The private card misleads despite calibration | prediction against official result is tracked; the margin widens when they disagree; riders |
| The harness itself is wrong | a null arm in every job, a daily stack race, planted slow builds; a change to the judge needs the owner and a replay of all past verdicts |
| Agents exploit the metric (reported in 73.8 % of kernel optimisations on one benchmark, abstract only [Reward hacking]) | exactness on full output, clean builds, no access to the protocol, the forced-on check |
| Privacy through a vendor (no plain guarantee from Google; 30-day retention at Anthropic with training off; no retention period found for the ChatGPT plan) or through rivals' text read as instructions | classes, clearance, `sealed`; rivals' text is data, read in a leg without credentials |
| This issue shows rivals how we work | it carries method and rounded figures, no finding about the benchmark; the owner decides whether to post it before the current contest ends |
| We build the harness instead of competing | M0 is three days and useful alone. Stop there if it is enough |

## 17. Open questions

1. Is round-the-clock use of these plans acceptable to the owner, given what the terms leave unsaid?
2. Are the plan tiers as assumed, is the Claude account verified, are the three training switches and paid overflow off? Only the owner can answer.
3. Until the owner clears Google, two families share private ideas and the third works on public trees. Is that acceptable, given the wish that all three share ideas?
4. Where does the supervisor run: an always-on machine or the owner's laptop? The host must stay awake.
5. Is a separate OS user enough for the worker zone, or do we need a virtual machine? A Linux container cannot use sign-ins stored in the macOS Keychain.
6. Codex: is `exec` for work plus the app-server for quota enough, or do we move to one app-server holding all threads when a second Codex leg is wanted?
7. Is there a hidden error per job, and where does it come from? (E0)
8. Do the 80 % and 50 % thresholds, and the estimate of `P_later`, hold after two or three more releases?
9. May a rented card of the same model be used, and with what spending limit?
10. Do new legs start from the champion or from a runner-up? The sources disagree; the default is the champion, with the largest-pool lane free to start elsewhere.
11. Are the included API credits claimed, and is a private lane worth the extra surface?

## 18. Contested points and how they were settled

Three designs and three critiques preceded this text. Where they disagreed, the choice made (the full table, with reasons, is in EVIDENCE.md, section 10):

- **First milestone:** the instrument alone, with a first panel; not a relay, not tool checks first. Instrument error was our largest loss.
- **Statistics:** jobs, not rounds; plan with 0.25 and measure it; the copy sets the error bar and never voids a job (D21, D22).
- **Pricing:** a default for long builds, not a gate; a low ceiling closes only what its arm removed (D12).
- **A level reading on a blind spot** is a `rider`; an unexpected counter is recorded and never blocks (D22, D24).
- **Agent channel:** file drop, harness commits, local clones; a separate OS user, with a virtual machine as fallback (D2, D3, D5).
- **Codex:** `exec` for legs and the app-server for quota. The evidence is silent, so the simpler one (open question 6).
- **Fleet:** one leg, then one per family with two card lanes; two builders per question, every free leg from a ceiling of 3 units (D27).
- **Kinds of work:** four templates, not seven. **Queue:** lifts before ceiling arms, since a lift loses value by the minute.
- **Exchange between families:** cards embargoed until the verdict, the board visible, Gemini on public trees only (D26, D29, D36).
- **Release:** a chance with a bad-draw term; 80 %, or 50 % when waiting is computed to be worse; the owner approves one tree hash, and a standing rule is off by default (D39, D40).
- **Unattended limit:** lease and stop file. **Pacing:** the per-window formula plus a per-leg cap at first (D32).
- **Control experiment:** two of three 24-hour blocks, none lost, a tie goes to the relay, after the family trial (E2).
- **Tests and dates:** the toy pack now and a simulator pack in M4; only M0 has a budget.

## 19. References

Research (preprints unless noted, most read in the relevant sections only; strength and transfer of each in EVIDENCE.md, section 7):

- [Swarm Scaling Laws] https://www.paradigm.xyz/writing/swarm-scaling-laws ; [Swarm Scaling Laws data], its released runs as recomputed by us: https://github.com/paradigmxyz/nanoclimb/releases/tag/experimental-runs-v1 ; [nanoclimb] https://github.com/paradigmxyz/nanoclimb
- [Paradigm 3] Swarms do not yet raise the roof: https://www.paradigm3.org/research/swarms/
- [Fork-and-Flush] https://arxiv.org/abs/2610.07447 ; [Stateless Language Agents] https://arxiv.org/abs/2610.07625
- [Accept rules] https://arxiv.org/abs/2612.15967 ; [Winner's curse] https://arxiv.org/abs/2610.09239 ; [AIRA2] https://arxiv.org/abs/2603.26499
- [CompoundingKernel] https://arxiv.org/abs/2611.19230 ; [DuoDiscover] https://arxiv.org/abs/2610.17184 ; [AutoScientists] https://arxiv.org/abs/2605.28655
- [PACE audit] https://arxiv.org/abs/2611.17610 ; [Simple baselines] https://arxiv.org/abs/2602.16805 ; [Parallel agent teams] https://arxiv.org/abs/2611.09798
- [Interaction Tax] https://arxiv.org/abs/2608.23541 ; [Correlated errors] https://arxiv.org/abs/2506.07962 ; [Epistemic admission] https://arxiv.org/abs/2609.30813 ; [DeLM] https://arxiv.org/abs/2606.10662
- [Reviewers] Are LLMs reliable code reviewers?: https://arxiv.org/abs/2603.00539 ; [Autonomous research] https://arxiv.org/abs/2612.15488 ; [Reward hacking] (abstract only) https://iclr.cc/virtual/2026/10018648
- [Orchestrator test] https://research.sideofmydesk.com/edition-2/ ; [Cursor] https://cursor.com/blog/scaling-agents ; [Anthropic multi-agent] https://www.anthropic.com/research/multiagent-systems

Vendor terms (read 2026-12-24; every vendor page used is listed in EVIDENCE.md, section 9): https://www.anthropic.com/legal/consumer-terms ; https://code.claude.com/docs/en/legal-and-compliance ; https://openai.com/policies/row-terms-of-use/ ; https://learn.chatgpt.com/docs/non-interactive-mode ; https://antigravity.google/terms

Field notes: our own retrospective of the first campaign. It stays private; only rounded, general results are quoted here.
