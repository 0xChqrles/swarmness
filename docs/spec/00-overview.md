# 00. Overview

This file specifies what swarmness is for, what it must achieve, what it leaves out, and the constraints every other spec designs against. It elaborates sections 1 to 4 of the [founding issue](../FOUNDING_ISSUE.md); figures and sources are in the [evidence appendix](../EVIDENCE.md), sections 2 to 4 and 7. Labels are the issue's: [M] measured by the cited source, [V] vendor documentation or terms, [R] a user report, [F] field notes, [C] our calculation, [O] our own choice.

## 1. Summary

swarmness runs a small swarm of coding agents from three model families on a hard problem that has a correctness check and a numeric score. It has one scarce and noisy machine to measure on, three flat-rate subscriptions, and rivals who copy whatever is published.

Amended by D42 (any-goal judges). From [M5](../milestones/M5.md) the harness takes any goal that the owner states in plain language, once that goal has a charter and a judge that a program has tested and the owner has locked. The problem described above is the first kind of goal; for the others the swarm itself proposes and builds the judge. What that adds, and what it cannot give, is in [11-goals-and-judges.md](11-goals-and-judges.md).

Amended by D59 (strategic partner and owner loop). From [M6](../milestones/M6.md) an optional owner-side strategic partner (*strategist*), a read-only team feed (`hx feed`) and one-way isolated owner 1-on-1 debriefs (`hx leg debrief`) sit strictly above the ledger for open-ended goals with heterogeneous workstreams. The execution tier stays 100 % free of model managers. Details are in [12-strategist-and-owner-loop.md](12-strategist-and-owner-loop.md).

| Principle | Consequence in the specs |
|---|---|
| The core is a measuring service, not an orchestrator | plain programs own the machine, the statistics, the memory, the privacy wall and the release: [01](01-architecture.md), [04](04-measuring-service.md) |
| Agents propose, build and ask for measurements; none can edit a verdict | an agent's only channel is a file drop: [01](01-architecture.md) |
| Agents are short, disposable sessions of official, unmodified tools | one thin adapter per tool: [06](06-adapters.md) |
| All state lives in files | a rate limit, a crash or a refusal costs one session, and any family the class allows continues: [02](02-data-model.md) |
| The harness must earn its place | [M4](../milestones/M4.md) compares it with one restarting agent: [experiments](../experiments.md) |

Starting agents in parallel is the solved part and is reused. The parts we found in no existing tool, and therefore build, are:

1. interleaved measurement as a queue primitive;
2. verdicts on statistics fixed in advance;
3. a registry of prices and closures with their reasons;
4. quota pacing across three plans;
5. a privacy class per vendor;
6. a release rule based on the chance of passing.

## 2. The problem, in brief

The field notes are a private record of three days on a ranked GPU benchmark: one team, one problem, figures rounded, categories assigned by hand. A *unit* is one point of that benchmark's score; a typical real gain was 0.3 to 0.75 units, and 0.3 is about 0.02 % of the score.

### 2.1 What limited us [F]

| Limit | Key figure | Answered by |
|---|---|---|
| Instrument bias | the same binary started two seconds later read about 1.8 units higher; our card read one code lineage 2 to 3.5 units above the official machine | D20, D23 |
| Instrument noise | standard deviation 0.31 for one full run, 0.23 per job over seven byte-identical copies, while our tools printed errors of 0.04 to 0.20 | D20 to D22 |
| Card time | about 8 jobs an hour when the card was ours; an evening lost to another user | [04](04-measuring-service.md), D25 |
| Effort | free ideation: five events, no gain; one family of settings re-tested about 14 times | D9, D12, D15 |
| Closures | our largest step after the first day reopened an idea closed in writing | D9, D12 |
| Release | released at about one chance in nine per run; first copies filed about 25 minutes later | [08](08-privacy-and-release.md) |
| Coordination | gains came from shared files with prices, not from chat; one misread average fed 13 of 28 ideas in one wave | D8, D19, D28 |

Copying is selective: of 258 published mechanisms, 85 were taken up by another team (median 47 minutes) and 173 never were. The threat is to good pieces.

### 2.2 What produced discoveries [F]

- **Accounting, not brainstorming.** 25 of 30 later pieces came from accounting for the gap between what must happen and what does (9), logs and traces that contradict an assumption (7), a measured ceiling followed by builders (5), and combination (4).
- **Several builders on one priced question** found pieces three times. One builder per unrelated idea found none.
- **Lifting a published piece** reached a first timed job in 11 to 14 minutes and was usually settled in 28 to 40. It keeps us level and never puts us ahead.

### 2.3 What the literature adds [M]

| Finding | Design consequence |
|---|---|
| Keeping a change because one run looked better accepts 45.8 % of identical candidates; looking after every run still accepts 11.4 % | looks fixed in advance (D22) |
| A fixed, hidden, consistent evaluation was worth about as much as eight times the GPUs | the instrument comes first (M0) |
| Fresh chat plus several branches scored 0.71 against 0.45 for one long run; a restart-on-stall rule never fired in 15 of 25 runs | short legs with a hard ceiling (D15) |
| 32 agents matched 16 at twice the spend; one restarted agent beat teams at equal tokens | a small fleet (D27) and a control experiment (E2) |
| 53 of 123 published wins of a team over a single greedy pass vanish against repeated sampling at equal cost | compare at equal cost (E2) |

### 2.4 What is not known

- **Nobody has measured our case**: several agents queueing for one noisy physical instrument, under flat-rate quotas, against rivals. Fleet size, the mixing of families and release timing rest on inference. The harness tests them on itself.
- **This harness does not find a large idea.** The official promotion step was about 6.5 units, some twenty small gains, and gains do not add in full. This is why questions are ranked by measured size and one lane always works on the largest pool (D17).
- **Some evidence goes against our choices**: criticism before compute, an orchestrator, and greedy acceptance each did well in one study, and restarting without branching did worse than one long run on 4 of 11 tasks. The issue states them in section 2.3. E6 tests a stateless adviser.

Amended by D51 and D53 (any-goal judges). Two more things are not known: whether a judge graded by models still agrees with the owner after days of optimisation against it, and whether any early number predicts an outcome in the world for a new account. No study of either was found. The harness measures both on itself, and stops accepting when the first fails.

### 2.5 Order of constraints

The constraints bind in this order. Agent count is not on the list. When two specs pull in different directions, the earlier constraint wins.

1. instrument error
2. card minutes
3. context hygiene
4. quota windows
5. secrecy

PROPOSED: the tie-break sentence above is this spec's reading; the issue gives the order only. It never overrides the rule that nothing private leaves without the owner's decision (goal 4).

## 3. Goals

The harness's own score is **confirmed gain per card-hour**. PROPOSED: the ids G1 to G7, in the issue's order.

| Id | Goal | Specified in | Shown by |
|---|---|---|---|
| G1 | A verdict that is right about as often as it says it is, at the lowest cost in card time | [04](04-measuring-service.md) | [M0](../milestones/M0.md): M0-T01, M0-T03, M0-T10 |
| G2 | Three model families that contribute independent ideas and build on each other's measured results | [05](05-work-lifecycle.md) | [M2](../milestones/M2.md), E4 |
| G3 | Every worker replaceable at any moment, by another family, from files alone | [02](02-data-model.md), [06](06-adapters.md) | [M2](../milestones/M2.md): M2-T02 |
| G4 | Nothing private reaches a vendor not cleared for it, or the public, without the owner's decision and a computed chance of success | [08](08-privacy-and-release.md) | [M2](../milestones/M2.md): M2-T03; [M3](../milestones/M3.md): M3-T03 |
| G5 | Days of unattended operation in which plan limits, throttles, crashes, host sleep and network loss lose nothing | [07](07-quota.md), [01](01-architecture.md) | [M1](../milestones/M1.md): M1-T01, M1-T05; [M2](../milestones/M2.md): M2-T07 |
| G6 | Any problem with a correctness check and a numeric score plugs in as a pack | [03](03-pack-interface.md) | [M4](../milestones/M4.md), the second pack |
| G7 | Proof that the swarm beats one restarting agent; if it does not, we run the one agent | [experiments](../experiments.md) | [M4](../milestones/M4.md), E2 |

Amended by D42 and D46 (any-goal judges). G6 is widened: any goal with a charter and a locked judge plugs in as a pack, and a correctness check with a numeric score is its first kind. PROPOSED G8: a judge that legs built is right about as often as its own tests say, and the harness says so when it stops agreeing with its anchors. It is specified in [11](11-goals-and-judges.md) and shown by [M5](../milestones/M5.md): M5-T04 to M5-T12.

## 4. Non-goals

| Not built | Note |
|---|---|
| Manager, reviewer, critic or judge agents | a program does the cheap part of criticism: the duplicate and closure checks |
| Debate, votes or chat between agents | disagreements become the cheapest experiment that separates the two views |
| Free-ideation lanes and blind sweeps on mature code | both gave nothing in the field notes [F]; parameter search is allowed in the coarse regime |
| A model client of our own, token extraction, scraping of web apps, account pooling or rotation | official tools only |
| Islands, model-judged tournaments and coded tree search, in version 1 | the evidence conflicts and comes from cheap, exact evaluators |
| Dozens of agents, a web interface, other people's accounts | |
| Problem-specific logic in the core | it belongs in a pack (D6) |

A pull request that adds one of these needs a change to the founding issue first.

Amended by D43, D51 and D52 (any-goal judges). The founding issue is a historical record and is not edited, so three rows above are narrowed by decisions instead, and wait for the owner's explicit yes ([Q17](open-questions.md#q17)).

| Row | What stays | What changes |
|---|---|---|
| judge agents | no agent issues a verdict, supervises, reviews or merges | legs may propose and build a judge, which a program tests and the owner locks |
| model-judged tournaments | no tournament, no vote, no critique that travels | a model may grade as a blind instrument, under a locked judge calibrated on the owner's ratings |
| islands | no migration, no resets, no coded tree search | for a goal of taste, a few lineages each keep a champion |

Amended by D59 (strategic partner and owner loop). One more row waits for the owner's explicit yes ([Q20](open-questions.md#q20)):

| Row | What stays | What changes |
|---|---|---|
| manager agents | no model supervises workers, reviews, merges, holds a lock, issues verdicts, or chats in the execution loop | an optional owner-side strategist sits above the ledger to discuss discoveries with the owner and propose or file strategic questions, with one exploratory lane kept outside its reach (D59 to D64); off by default and tested in E9 |

Two non-goals are added: promising an outcome in the world; and moving a metric by any means but the work itself, such as bought or automated engagement, other accounts or scraping.

## 5. Constraints as design inputs

### 5.1 Three subscriptions, no API spend

| | Claude | ChatGPT | Google |
|---|---|---|---|
| Plan as bought, and today [V] | "20x", now Ultra: ten times the Pro plan's usage per week; no five-hour limit once the account is verified; Fable models capped at half the week | "5x", now Pro 100: a weekly limit only | "20x", AI Ultra: a five-hour refresh up to a weekly limit |
| Official tool | `claude` | `codex` | `agy` |
| Size, none published | about $2,000 a week at API prices, two user-side measurements (weak) | unknown between about $350 and $1,000 a week | no usable figure |
| What binds first | the week | concurrency: 429s at 2 to 5 streams with quota left [R] | metering; large contexts rejected with quota left [R] |

Consequences:

1. Plan by the week. Two of the plans have no five-hour limit, so a swarm can burn a week in a day.
2. Measure our own budget from the first leg. No published size is trusted.
3. Treat a 429 as several different failures (D33).
4. Expect the plans to feed roughly **3 to 6 always-on workers** in all, a calculation from thin data [C].
5. Claude usage counts half until 2027-01-03, so quota samples taken before then are not used for planning [V].

VERIFY (M0): the mapping of the tiers as bought to these plan names is the research's assumption; the owner confirms it.

### 5.2 What the terms say about unattended use [V]

| Vendor | What is documented | What is left open |
|---|---|---|
| Google | permits "running the unmodified Antigravity harness through its supported interfaces", including as a subagent of another harness and headless; prohibits its tokens in other software, use as a raw model proxy, and pooling entitlements | explicit on this use; its data terms are the open point (D36) |
| Anthropic | documents headless `claude -p`, a token for scripts and parallel agents on a plan sign-in; says limits "assume ordinary, individual usage" and may be enforced "without prior notice" | no definition of "ordinary"; nothing found on round-the-clock or multi-session use by one person |
| OpenAI | lists `codex exec` as a plan feature and recommends API keys for automation; its terms prohibit to "automatically or programmatically extract data or Output" | the two are not reconciled; nothing found on unattended or multi-session use |

The design works inside this:

- official unmodified tools, each keeping its own agent loop;
- one account per vendor and one human owner;
- a small fleet, paced with a reserve, with paid overflow off;
- a lease the owner must renew, and a stop switch;
- operation on two families if one is lost.

This reduces the uncertainty and does not remove it. **No file in this repository may claim that the terms permit round-the-clock use.** Details are in [10-risks-and-terms.md](10-risks-and-terms.md).

### 5.3 One scarce, noisy evaluator

- The card is a physical device we do not fully control: thermal state, other users, a queue. Only the timed run may hold it.
- A verdict costs four to five jobs on average, so one card yields fewer than two verdicts an hour [C]. Quota and card therefore agree on a small fleet.
- Our card only *predicts* the official machine. Every comparison across code lineages needs calibration (D23).

### 5.4 Copiers

- Anything in a published artifact, notes and dead ends included, can be in rivals' trees within one official queue length.
- So knowledge has a class (D35, D36), the official evaluator is never a screen for private work (D38), and a release gets one or two exclusive runs (D39).

### 5.5 The owner's attention

Amended by D42 (any-goal judges). For a goal of taste or a goal in the world the owner is an evaluator with a budget: a charter, one adoption, about 50 rated pairs before a lock, fresh pairs at every promotion and each week, rulings, and a batch of approvals a day. The charter states the minutes per week. A goal of taste makes progress no faster than those ratings arrive, and with none it stops accepting. Where the judge is the owner or the world, this constraint takes the place of card minutes in the order of section 2.5.

## 6. Where to read next

| To build | Read |
|---|---|
| the instrument | [M0](../milestones/M0.md), [04](04-measuring-service.md), [02](02-data-model.md), [03](03-pack-interface.md) |
| the first unattended night | [M1](../milestones/M1.md), [01](01-architecture.md), [05](05-work-lifecycle.md), [06](06-adapters.md), [07](07-quota.md) |
| anything, to know why | [decisions](../decisions.md), [open questions](open-questions.md), [glossary](../glossary.md) |
