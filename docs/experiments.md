# Experiments the harness runs on itself

This file defines the experiments E0 to E6: the question, the arms, the matched control, the measure, the decision rule and the moment of each. It elaborates section 15 of the [founding issue](FOUNDING_ISSUE.md); the statistics are in section 3 and the literature in section 7 of the [evidence appendix](EVIDENCE.md). The tasks that build what they need are in [M4](milestones/M4.md).

Amended by D46 and D48 (any-goal judges). E7 and E8 are added below. They test the two parts of the any-goal amendment for which no study was found, and run after [M5](milestones/M5.md).

Amended by D59 (strategic partner and owner loop). E9 is added at the end. It extends E6 to open-ended, multi-workstream goals and runs after [M6](milestones/M6.md).

## Rules for all of them

1. **Size and decision rule are written to the ledger before an experiment starts.** A plan changed afterwards is a new experiment.
2. Arms run in the same period and share the queue equally, so drift hits both.
3. Assignment to arms is random where the design says so, made by a program, with its seed recorded.
4. Gains count only when the judge says `accepted`. Card jobs, card hours and quota are reported for every arm, unused slots too.
5. The harness's own score is **confirmed gain per card-hour**. A rough starting point to beat: about 0.07 units per card-hour, from our last two working windows (about 61 card jobs for one private piece of +0.5; job counts are one reader's count) [F].
6. No experiment publishes anything or uses the official evaluator.

OPEN: except for E2, the founding issue gives no sizes. They are chosen when the plan is written, from the spread that E0 measured and the confirmed gains per job seen so far. If the card time available can show only a large effect, the plan says so before it starts.

## Overview and order

| | Question | Decides | When |
|---|---|---|---|
| [E0](#e0-how-noisy-and-how-biased-is-the-instrument) | How noisy and how biased is the instrument? | every constant of section 8 of the issue | M0, then in every job |
| [E1](#e1-which-family-yields-most-here) | Which family yields most here? | routing, and the control family of E2 | first in M4 |
| [E2](#e2-does-the-swarm-beat-one-restarting-agent) | Does the swarm beat one restarting agent? | the default mode | after E1 |
| [E3](#e3-a-page-of-measured-facts-or-clean-code-only) | A page of measured facts, or clean code only? | the fact page of the brief | M4 |
| [E4](#e4-do-two-families-beat-two-sessions-of-one) | Do two families beat two sessions of one? | the mixing bet of D26 | M4 |
| [E5](#e5-does-pricing-first-pay) | Does pricing first pay? | the default of D12 | M4 |
| [E6](#e6-does-a-stateless-adviser-improve-the-ranking) | Does a stateless adviser improve the ranking? | whether an adviser is added | M4, last |
| [E7](#e7-does-a-family-do-better-under-a-judge-it-helped-write) | Does a family do better under a judge it helped write? | rule S5 of the separation | after M5 |
| [E8](#e8-does-the-gaming-test-find-what-workers-later-exploit) | Does the gaming test find what workers later exploit? | the attacker's allowance | after M5 |
| [E9](#e9-does-the-strategic-partner-improve-open-ended-goals) | Does the strategic partner improve open-ended goals? | whether the strategist earns its quota and owner minutes | after M6 |

E1 must come before E2. PROPOSED: E3, E4 and E5 run after E2, in the order of the issue, because E2 may make the relay the default and so change what is worth testing. E4 has no object if the relay wins.

## The experiments

### E0 How noisy and how biased is the instrument?

- **Question:** How noisy and how biased is the instrument? Does a hidden error per job exist, and where does it come from (open question 7)?
- **Arms:** the base and its byte-identical copy; the base and a copy with two extra seconds of set-up.
- **Matched control:** the base itself, interleaved in the same job.
- **Measure:** the spread per round and per job of copy-minus-base; its mean with a standard error; what the start-up delay does to the score.
- **Decision rule:** the measured values replace the planning values (0.43 per round, 0.25 per job) and with them every constant of section 8. Below 20 null jobs every verdict prints `spread provisional`. A per-job spread clearly above what the rounds inside a job explain means that a hidden error exists.
- **When:** M0, as M0-T01 and M0-T02, then for ever through the copy in every job. A new protocol version starts a new null history.
- **Needs:** M0-08

### E1 Which family yields most here?

- **Question:** Which family yields most here?
- **Arms:** each family that the question's class allows, on the same priced questions.
- **Matched control:** the same questions, the same base, the same brief and the same card allowance for each family, each blind to the others.
- **Measure:** confirmed gain per percent of weekly quota, and per card job, by family and kind of work.
- **Decision rule:** the result sets the routing of D27, and the family that yields most becomes the control of E2. OPEN: how to rank when the two measures disagree. PROPOSED: per card job for E2's control, since the card binds before quota; both for routing.
- **When:** first experiment of M4, once M2 passes.
- **Needs:** M4-01

OPEN: every price we measure is `private` (D35), and Google is cleared for `open` only until the owner decides otherwise ([Q3](milestones/M0.md#q3-is-it-acceptable-that-googles-family-works-on-public-trees-only)), so Gemini cannot receive a priced question with its price. PROPOSED: compare Claude and GPT on private questions. Compare all three only on questions about public trees, with the price left out of every family's brief, and report that part separately.

### E2 Does the swarm beat one restarting agent?

- **Question:** Does the swarm beat one restarting agent?
- **Arms:** the full harness, against one relay: one agent restarted in fresh sessions, on the same bench.
- **Matched control:** the relay runs on the family that yielded most in E1. Three blocks of 24 hours. Both sides start from the same champion with separate ledgers and own alternate card slots. A side with nothing to measure gives its slot to a null run, and unused slots are reported. Quota used is reported for both.
- **Measure:** at the end of a block the two trees are raced for up to 8 jobs under the normal verdict rule. A win is an `accepted` verdict; anything else is a tie.
- **Decision rule:** the swarm must win at least two blocks and lose none. Otherwise the relay becomes the default, because it costs less quota.
- **When:** after E1.
- **Needs:** E1, M4-03

Three blocks can show a large advantage, not a small one. If each block were a coin toss, this mark would be passed at most 12.5 % of the time [C]. The relay is the harness of M1, moved to the family E1 names; the night of M1 itself ran on Claude and is only a first look at this arm.

PROPOSED: the issue does not define a lost block. It is one where the same race gives the relay's tree a mean at least 2.0 standard errors above the swarm's, the mirror image of a win. No second race is run.

### E3 A page of measured facts, or clean code only?

- **Question:** Does a fresh leg do better with one page of measured facts, or with clean code only?
- **Arms:** the normal brief with its fact page; the same brief without it.
- **Matched control:** the same questions, with legs assigned to the arms at random.
- **Measure:** confirmed gain per card job.
- **Decision rule:** keep the page if confirmed gain per card job is no worse with it.
- **When:** M4. No study compared the two on real hardware.
- **Needs:** M4-01

### E4 Do two families beat two sessions of one?

- **Question:** Do two families beat two sessions of one family?
- **Arms:** pairs of builders from two families; pairs of builders from one family.
- **Matched control:** the same questions, with pairs assigned at random. Both members of a pair are blind to each other.
- **Measure:** confirmed gain, and the number of distinct mechanisms.
- **Decision rule:** it decides the mixing bet of D26. OPEN: the issue names the two measures and no threshold; the plan must state one, and what follows when gain and variety disagree. PROPOSED: gain decides, variety is reported.
- **When:** M4, if the swarm is still the default after E2.
- **Needs:** M4-01, E1

### E5 Does pricing first pay?

- **Question:** Does pricing first pay?
- **Arms:** accounts and prices first, then builders; builders sent straight to the champion.
- **Matched control:** the same base, period, families and share of the queue. The jobs spent on ceilings count against the first arm.
- **Measure:** confirmed gain per card job.
- **Decision rule:** it sets the default of D12. PROPOSED: a tie drops the default of pricing first, since the simpler way then costs less.
- **When:** M4.
- **Needs:** M4-01

### E6 Does a stateless adviser improve the ranking?

- **Question:** Does a stateless adviser improve the ranking of questions?
- **Arms:** the scheduling rules only; the rules plus one fresh call per scheduling round.
- **Matched control:** the same ledger rules, period and share of the queue.
- **Measure:** confirmed gain per card job; the adviser's share of the tokens.
- **Decision rule:** add the adviser only if it is better. It helped in all four comparisons of one study, at under 1 % of the tokens. OPEN: the threshold, written in the plan.
- **When:** M4, last. It is the only experiment that adds a component, which must not be built before its plan is written.
- **Needs:** M4-01, E2

An adviser proposes an order and no more. It never supervises a leg, judges a result or approves another agent's work.

Amended by D46 and D48 (any-goal judges). The two experiments below follow the rules above, with one change to rule 4: under a judge that is not of kind `program`, what counts is a base that passed the audit and, for a goal of taste, the owner's check. Grading sessions and the owner's minutes are reported beside card jobs and quota.

### E7 Does a family do better under a judge it helped write?

- **Question:** Does a family do better under a judge it helped write?
- **Arms:** entries by a family that wrote a part of the judge; entries by a family that wrote none.
- **Matched control:** the same goal, judge version and period; families assigned to judge building by a program, with its seed recorded.
- **Measure:** the share of a family's confirmed stacks that the audit or the owner's check then rejects.
- **Decision rule:** keep rule S5 if authors are rejected more often; widen it to the working part if the gap is large; drop it if there is none. OPEN: the thresholds, written in the plan.
- **When:** after M5, on the first real goal with a judge that legs wrote. No study was found of judges written by several families and tested across them.
- **Needs:** M5-12

### E8 Does the gaming test find what workers later exploit?

- **Question:** Does the gaming test find what workers later exploit?
- **Arms:** one `break` leg with three exploit requests; two `break` legs of different families with the same total.
- **Matched control:** the same draft judge; the attacker's family, model and allowance recorded with each result.
- **Measure:** of the exploits met later (audit failures, upheld judge issues), the share whose mechanism a `break` leg had found before the lock.
- **Decision rule:** raise the allowance or add a second attacking family if the share is low. OPEN: the threshold, written in the plan.
- **When:** after M5, over the first judge versions of a real goal. The gaming test is a bound, and this measures how loose it is.
- **Needs:** M5-12

Amended by D59 to D64 (strategic partner and owner loop). E9 tests the strategic tier of [12-strategist-and-owner-loop.md](spec/12-strategist-and-owner-loop.md) on an open-ended goal against the fixed scheduler plus the owner alone.

### E9 Does the strategic partner improve open-ended goals?

- **Question:** On an open-ended goal with heterogeneous workstreams (taste or world), does running the optional persistent strategist above stateless legs beat the fixed scheduling rules plus the owner alone?
- **Arms:** the fixed scheduler + owner (`hx feed`, `hx ask`); the same + the strategist (`propose` or `file` mode, within `strategist_share`, with one unsteered lane kept in both arms).
- **Matched control:** the same goal, locked judge version, cleared families, quota budget and owner-minute budget (including `hx talk` minutes in the strategist arm).
- **Measure:** confirmed progress toward the done rule (owner-confirmed bases or observed outcome gains) per percent of quota and per owner minute, plus the number of distinct mechanisms discovered (comparing steered vs unsteered lanes).
- **Decision rule:** keep the strategist enabled for open-ended goals only if confirmed progress per owner minute and per quota unit is no worse and diversity does not drop below the control; otherwise keep it off by default. OPEN: the exact thresholds and block length, written in the plan before E9 starts.
- **When:** after M6, first on `toy-world` (multi-workstream scenario) and then on a real open-ended goal.
- **Needs:** M6-08, M4-01
