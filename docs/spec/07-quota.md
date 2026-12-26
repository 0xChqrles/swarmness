# 07. Quota

This file specifies how the runner budgets three flat-rate plans: the quota ledger, how each tool's quota is read, the pacing rule, the cap on early legs, how a plan limit and a throttle are told apart, how the harness waits and wakes, how a question moves to another family, and the checks that must all pass before any leg starts. It elaborates sections 4.1 and 10 of the [founding issue](../FOUNDING_ISSUE.md) (decisions D32 and D33, with D27, D30 and D34) and sections 3, 4 and 5 of the [evidence appendix](../EVIDENCE.md). The commands and signals of each tool are in [06-adapters.md](06-adapters.md); the records are in [02-data-model.md](02-data-model.md), section 5.7.

Constants marked [O] are the founding issue's own starting values. They are settings, not facts.

## 1. What is known, and what follows

| | Claude | ChatGPT | Google |
|---|---|---|---|
| Plan [V] | Ultra: "10 times the Pro plan's usage every week"; no five-hour limit once the account is verified; one pool for the web, desktop and coding tools; Fable models up to 50 % of the weekly limit, from the same pool | Pro 100: "Pro plans currently have no five-hour limit"; a weekly limit only, shared between ChatGPT and Codex | AI Ultra: the Gemini quota refreshes every five hours until a weekly limit is reached; Gemini models share one pool |
| Size | none published; about $2,000 a week at API prices from two user-side measurements (weak) | none published; unknown between about $350 and $1,000 a week | none published; no usable figure |
| What binds first | the week | concurrency: 429s at 2 to 5 streams with quota left [R] | metering; large contexts rejected with quota left [R] |

Consequences:

1. **Plan by the week.** Two of the three plans have no five-hour limit, so nothing stops a swarm from burning a week in a day. "A single burst of heavy activity, such as a large workflow fanout, can exhaust the weekly allowance" [V].
2. **Measure our own budget from the first leg.** No size is published, and two measurements of one plan differ 5.6x.
3. **A 429 is several different failures** (section 5).
4. **The pools are shared with the owner.** The owner's own use of the same accounts lowers what the harness may use, and the ledger shows it (section 2.3).
5. The plans can feed roughly 3 to 6 always-on workers in all, a calculation from thin data [C]. Logging the percentage of weekly quota per finished leg replaces that calculation within a week.

VERIFY (M0): D-01. The mapping of the tiers as bought to these plan names, and whether the Claude account is verified, are the research's assumptions. The owner confirms them.

## 2. The quota ledger

### 2.1 Windows

A window is a period over which a plan counts usage, with a reset time. PROPOSED names:

| Provider | Window | Length | Exists when |
|---|---|---|---|
| `claude` | `week` | 7 days | always |
| `claude` | `five_hour` | 5 hours | only while the account is not verified |
| `codex` | `week` | `windowDurationMins` as reported | always |
| `agy` | `week` | 7 days | always |
| `agy` | `five_hour` | 5 hours | always |

- A window is identified by (provider, window). Its reset time is `r`; its opening time is `s = r - length`.
- OPEN: the Fable cap (half the week, inside the same pool) is a limit of its own, and no way to read its used share is recorded. Until one is, Fable legs are counted by the harness: PROPOSED, at most a number of Fable legs per week set by the owner, zero by default.
- Claude's limit texts have Opus and Sonnet variants [V], so limits per model may exist. PROPOSED: such a limit closes the provider for that model only, and is recorded as a window named after the model.
- VERIFY (M0): D-10. The bucket names of `agy usage --json` on the paid plan decide how its windows are mapped.

### 2.2 Samples

One `quota_sample` per reading. The founding issue gives the fields: provider, window, used fraction, reset time, source. The harness stamps the time.

| Field | Meaning |
|---|---|
| `provider`, `window` | section 2.1 |
| `used` | fraction of the window used, 0 to 1. A tool that reports what is left is converted |
| `resets_at` | the reset time the tool reported; absent if it gave none |
| `source` | the reading it came from ([06](06-adapters.md), sections 4.2, 5.2, 6.2) |
| `leg` | the leg it was taken for, if any |
| `usable_for_planning` | false for Claude samples taken before 2027-01-03 16:00 PT, when usage counts half [V] |

When a sample is taken:

| Moment | Why |
|---|---|
| before every leg starts | the pace check needs a fresh value; stored as the leg's quota before |
| after every leg ends | stored as the leg's quota after |
| at every supervisor start, before any dispatch | after a crash or a sleep nothing is assumed |
| when a `limit` event arrives in a stream | the limit's own reset time is the best one |
| when a wait ends | to confirm that the window really reopened |
| while a provider is idle, PROPOSED every 30 minutes | to see the owner's own use |

A sample is **fresh** for a start decision if it was taken after the last leg of that provider ended, and, PROPOSED, less than 15 minutes ago.

Constraint: while a leg of `codex` or `agy` runs, its provider is not probed, because the probe would be a second process on the same sign-in ([06](06-adapters.md), sections 5 and 6). With one session per provider this costs nothing.

### 2.3 What the ledger derives

A **quota point** is one percentage point of a window.

| Value | How | Used by |
|---|---|---|
| points per leg | quota after minus quota before, per window | the cap of section 4; the alert below |
| cost of a point | tokens by type spent in legs, divided by points used, per provider | planning; re-derived weekly |
| points per kind | median points per leg, by kind and family | the cap ends when ten legs of a kind exist |
| outside use | the rise in `used` between two samples with no leg in between | `hx status`; pacing sees it automatically |
| confirmed gain per percent of weekly quota | by family and kind | routing (D27), experiment E1 |

- Samples with `usable_for_planning` false enter none of the derived values. Pacing still uses them, because the pace rule works on the fraction the vendor reports.
- If two legs of one provider overlap, PROPOSED: the points of the overlap are split between them in proportion to their tokens.
- **Alert on a jump.** PROPOSED: a leg that used more than three times the median points of its kind raises an alert. One vendor's quota was reported to fall about 2.6 times faster when a background check ran out of its own quota [R].
- All three vendors changed plans or limits this autumn. The weekly re-derivation is what notices the next change.

## 3. Pacing (D32)

For a window opened at `s` and resetting at `r`, a provider may start a leg at time `t` only while

```
used(t) <= (1 - q) * (t - s) / (r - s) + b
```

| Symbol | Meaning | Starting value [O] |
|---|---|---|
| `used(t)` | the latest fresh sample of that window | |
| `q` | the reserve, kept for release days and the owner's own use | 0.2 |
| `b` | the burst, a small allowance above the line | 0.05 |

Rules:

1. The rule must hold for **every** window of the provider. One window over pace is enough to refuse.
2. It is checked when a leg is about to start. It never stops a leg that is running.
3. A provider that fails it is in state `paced` (section 6) and wakes when the line has caught up:
   `t_wake = s + (used - b) / (1 - q) * (r - s)`. The check is repeated then, on a fresh sample.
4. With no fresh sample, or with `used` unknown, no leg starts on that provider. The harness probes and tries again.
5. A window with no reset time and nothing used has not opened yet and constrains nothing.
6. The reserve is never used without the owner. At the reset the line stands at `1 - q + b` = 0.85, so with these values the harness leaves at least 15 % of every window.

OPEN: the founding issue names no command for changing `q` and `b` or for granting the reserve. PROPOSED: they are values in the deployment's configuration, which only the owner edits; a change takes effect at the next supervisor start and is written to the ledger with it (`settings` of `supervisor.started`).

OPEN: doctor item D-06 allows the answer "quota is read from `system/api_retry` only" for Claude. That source gives a reset time during a limit and no used fraction between legs, so rule 4 would then refuse every Claude leg, and D-16 would fail. The founding issue gives no fallback for pacing without a used fraction.

### 3.1 Worked examples

All with `q` = 0.2 and `b` = 0.05.

| Share of the window gone | The line allows up to |
|---|---|
| 0 % (just opened) | 5 % |
| 10 % | 13 % |
| 30 % | 29 % |
| 50 % | 45 % |
| 90 % | 77 % |
| 100 % (the reset) | 85 % |

**Example 1: on pace.** A weekly window is 30 % gone (about 2 days 2 hours). The line allows 29 %. The sample says 28 %: a leg may start. This is the passing case of M1-T03.

**Example 2: over pace.** Same moment, the sample says 60 %. No leg starts. The provider wakes when `(0.60 - 0.05) / 0.8` = 68.75 % of the window has gone: 115.5 hours after it opened, about 4 days 19 hours. Until then its questions go to other families (section 7). This is the failing case of M1-T03.

**Example 3: two windows.** Google's five-hour window is 2 hours old (40 % gone): the line allows 37 %. Its sample says 50 %. The weekly window is on pace. No leg starts, because one window is over. The provider wakes when 56.25 % of the five hours has gone, 49 minutes later.

**Example 4: the owner's own use.** After leg A the weekly sample says 20 %. Two hours later, with no leg in between, the sample before leg B says 26 %. The ledger records 6 points of outside use. Pacing uses 26 %: the owner's use has moved the harness closer to the line, and nothing else needs to know why.

**Example 5: start of the week.** The window has just reset. The line allows 5 %. The harness may start legs at once, and after that it can use about 0.8 points per 1 % of the week that passes, about 11 points a day.

## 4. The cap on early legs (D32)

The first ten legs of a kind also carry a cap in quota points, because the median cost of a kind has no data in the first week.

| Rule | Value |
|---|---|
| Scope | PROPOSED: counted per kind and per provider: the first ten legs of `build` on `claude`, and so on |
| Cap | PROPOSED: 2 points of the weekly window per leg, a setting |
| Where the cap comes from | [C]: at about $2,000 a week and $2.9 to $6.6 per worker-hour, a 90-minute leg on Claude costs about 0.2 to 0.5 points. The cap is several times that. For Codex the same arithmetic gives up to about 3 points on the smallest budget estimate; for Google there is no figure |
| After ten legs | the cap ends for that kind and provider. Pacing and the alert of section 2.3 remain |

How it is enforced, PROPOSED:

1. Where the adapter can read quota during a session (a `limit` or usage event that carries a fraction), the runner stops the leg when the cap is passed. A leg stopped this way is closed from its files like a leg stopped at its ceiling.
2. Where it cannot, the cap is checked when the leg ends. A leg found over the cap raises an alert, and no further leg of that kind starts on that provider until the owner has looked.
3. Until 2027-01-03 16:00 PT, Claude reports half the real use. The cap is applied to the reported number; these legs do not count towards the ten.

OPEN: the founding issue states that the cap exists and gives neither its size nor how it is enforced during a leg.

## 5. Telling a limit from a throttle (D33)

All three vendors return 429-like errors that are not quota [V, R]. The harness classifies before it does anything. The signals are in [06-adapters.md](06-adapters.md), section 3.1; this table says what each class means for quota.

| Class | What it is | Provider afterwards | Question afterwards |
|---|---|---|---|
| `QUOTA(resets_at)` | the plan's limit for a window is reached | `closed` until the reset plus jitter | moves to another family its class allows |
| `QUOTA(null)` | a limit with no reset time | probe; if still unknown, `closed` for 30 minutes, then double | moves |
| `THROTTLE` | a refusal with quota left | `closed` for a back-off of minutes; its session limit is halved | not sent again to this provider during the back-off; may move |
| `CONTEXT` | the session was too large | unchanged | a fresh leg from files with a smaller brief |
| `AUTH` | sign-in lost | `disabled` until the owner signs in again | moves |
| `DENIED` | a tool call was denied | `quarantined` until `hx doctor` passes | moves |

How a throttle is recognised as not being quota:

1. the vendor's text or event says so ("not your usage limit"; "exceeded retry limit, last status: 429"); or
2. a probe right after the failure shows quota left on every window; and
3. for `agy`, the context was small (otherwise it is `CONTEXT`).

If none of these can be established, the cautious class is `QUOTA(null)`: the harness waits and probes, and never resends at once.

Constants, all PROPOSED except where the first-night table gives them:

| Constant | Value | Source |
|---|---|---|
| jitter added to a reset time | a random 1 to 5 minutes | PROPOSED |
| wait when a limit has no reset time | 30 minutes, then double | first-night table |
| throttle back-off | 10 minutes, doubling on each further throttle within an hour, at most 80 minutes | PROPOSED; reported waits were 63 to 578 seconds [R] |
| what counts as a burst of throttles | a leg ending as `THROTTLE`, or three `limit` events with `what: throttle` within 10 minutes on one provider | PROPOSED |
| Claude watchdog cap | 300000 ms ([06](06-adapters.md), section 4) | PROPOSED |

**The Claude watchdog.** With the retry watchdog on and a short maximum wait, the tool itself rides out a brief throttle inside the leg, and a long wait fails at once and returns to the harness (D33). A leg never sleeps for hours: a session asleep for hours holds a claim and a stale context [O].

**Codex.** A throttle is never answered by interrupting the session and sending it again. In one report that earned a new delay [R].

## 6. Provider states, waiting and waking

The harness owns every wait (D33). The states below are PROPOSED; they are stored with `provider.changed` events ([02-data-model.md](02-data-model.md), section 5.7).

| State | Meaning | Legs may start |
|---|---|---|
| `open` | nothing stands in the way | yes, if every check of section 8 passes |
| `paced` | a window is over the pacing line | no, until `t_wake` |
| `closed` | waiting out a plan limit (`reason: QUOTA`) or a throttle back-off (`reason: THROTTLE`), with `until` | no, until `until` |
| `quarantined` | the tool changed version, failed `hx doctor`, or denied a tool call | no, until `hx doctor` passes |
| `disabled` | the sign-in is lost, or the owner switched the provider off | no, until the owner acts |

| From | Event | To |
|---|---|---|
| `open` | pace check fails on a fresh sample | `paced` |
| `paced` | `t_wake` reached and the check passes on a fresh sample | `open` |
| `open`, `paced` | `QUOTA(resets_at)` | `closed` until `resets_at` plus jitter |
| `open`, `paced` | `QUOTA(null)` and the probe gives no reset time | `closed` for 30 minutes, doubling each time |
| `open`, `paced` | a burst of throttles | `closed` for the back-off; `session_limit` halved |
| `closed` | `until` reached | probe. Quota left and the pace check passes: `open`. Over pace: `paced`. Still at the limit: `closed` again |
| any | `AUTH` | `disabled` |
| any | `DENIED`, a version change, a failed `hx doctor` | `quarantined` |
| `quarantined` | `hx doctor` passes for the pinned version | probe, then `open` or `paced` |
| `disabled` | the owner signs in and `hx doctor` passes | probe, then `open` or `paced` |

Rules:

- **Waking always starts with a probe.** A reset time is a promise by the vendor; the sample is the fact.
- **Running legs.** A provider that becomes `paced` lets its running legs finish. A provider that becomes `closed` for `QUOTA` has, by definition, a leg that just ended; any other leg of that provider will end the same way and is left to do so.
- **Halving.** The session limit is halved, rounded down, and never goes below one. It rises by one after a day without a throttle, up to the ceiling of [06-adapters.md](06-adapters.md), section 7 (D-14). Subagents count as sessions (D34).
- **All providers waiting.** The supervisor sleeps to the earliest `until` or `t_wake`. The bench goes on with queued confirmations, since measuring uses no quota. One alert is sent.
- **Host sleep and clock jumps.** After a jump between wall-clock and monotonic time, every wait is recomputed from wall-clock time, quota is probed before any dispatch, and nothing is marked `HUNG` because of the jump.
- **A parked leg is not a waiting provider.** A leg in state `waiting` for a job holds no provider slot, uses no quota, and its ceiling clock stops (D15). It is specified in [05-work-lifecycle.md](05-work-lifecycle.md). When its job ends, the leg is resumed or replaced only if the checks of section 8 pass at that moment; otherwise the verdict waits in the ledger.

## 7. Moving a question to another family

When a leg ends as `QUOTA`, or its provider is `paced`, `closed`, `quarantined` or `disabled` with the question still open:

1. The runner snapshots the clone as it does at every end of a leg.
2. It lists the families that may take the question: the class of the question must not exceed the vendor's clearance ([08](08-privacy-and-release.md)), the provider must be `open`, and the checks of section 8 must pass.
3. PROPOSED order among them: a family that has not yet worked on this question, then the family with the highest confirmed gain per percent of weekly quota for this kind (D27).
4. The successor receives the recompiled brief, the diff of the last snapshot against the base, and the question's verdicts. It receives no stream of the first leg (D7).
5. If no family may take it, the question waits for the first provider that reopens. Nothing is lost: all state is in files.

| Class of the question | Claude limited | Codex limited | Both limited |
|---|---|---|---|
| `open` | Codex or Gemini | Claude or Gemini | Gemini |
| `private`, Google not cleared | Codex | Claude | waits |
| `sealed` to one family | waits if it is that family's provider | same | waits |

- The brief is compiled again for the new family, so the class check is made again. A question is never moved by copying a brief.
- PROPOSED: a leg ended by `QUOTA` or `THROTTLE` is not a failure of the question. It does not count towards "the same question fails twice" or towards the three legs of D16. The counters are specified in [05-work-lifecycle.md](05-work-lifecycle.md).
- A refusal by a model's safeguards (`REFUSED`) is never moved automatically. The owner is shown it and may reassign the question (section 9 of the founding issue).

## 8. The checks before a leg starts

**No leg starts with an API-key variable set, without a lease, or over pace** (M1-T03). The full list, checked in this order (PROPOSED order); the first failure is recorded as `start.refused` and nothing is spawned:

| # | Check | Reason recorded | Specified in |
|---|---|---|---|
| 1 | no `STOP` file; not paused, not draining | `stop`, `paused` | [09](09-owner-controls.md) |
| 2 | a live lease | `no_lease` | [09](09-owner-controls.md) |
| 3 | the adapter's `preflight` passes: pinned version, `hx doctor`, no API-key variable, overflow attested off, sign-in | `preflight:<reason>` | [06](06-adapters.md), section 2.1 |
| 4 | the provider is `open` | `provider:<state>` | section 6 |
| 5 | the class of the compiled brief does not exceed the vendor's clearance | `class` | [08](08-privacy-and-release.md) |
| 6 | a fresh sample exists for every window | `quota_unknown` | section 2.2 |
| 7 | the pace rule holds on every window | `over_pace:<window>` | section 3 |
| 8 | sessions of this provider, subagents included, are below its session limit, and the fleet is below its size | `sessions` | section 9 |
| 9 | the disk is below its watermark | `disk` | [09](09-owner-controls.md) |

- A refused start changes nothing but the record. The question stays open and is offered to the next family, or tried again later.
- PROPOSED: the reason is written once when it first applies to a provider, and again only when it changes, so a paced night does not fill the ledger.
- The lease, the `STOP` file and pause are read at every pass of the supervisor's loop, not only at start-up.

Amended by D42 (any-goal judges). From M5 three checks join the list, after check 2:

| Check | Reason recorded | Specified in |
|---|---|---|
| a charter that the owner recorded exists for the question's goal, in state `draft` or `active` | `no_charter` | [11](11-goals-and-judges.md#3-the-goal-charter-d42) |
| the goal has a locked judge; or the leg is of kind `measure-design`; or a plan is adopted and the leg is of kind `judge-build` or `break`, or is a grading session | `no_judge` | [11](11-goals-and-judges.md#134-scheduling) |
| the charter's budget line for this leg is not used up: `quota_share`, and `grading_share` for a grading session | `goal_budget` | [11](11-goals-and-judges.md#3-the-goal-charter-d42) |

A grading session counts as a session of its provider (check 8) and is paced like any leg.

Amended by D60 (strategic partner and owner loop). From M6 automated strategist wake-ups pass the same checks (1 to 9, plus charter and clearance) and add one budget check:

| Check | Reason recorded | Specified in |
|---|---|---|
| the charter's `budget.strategist_share` is not used up (default 0.05 of the goal's quota share) | `strategist_budget` | [12](12-strategist-and-owner-loop.md#42-budget-strategist_share) |

When `strategist_budget` trips, automated strategist wake-ups pause with alert `goal_budget_spent` while execution legs keep running. Interactive `hx talk` and `hx leg debrief` usage is logged against the provider's window as owner-initiated usage.

Amended by D65 and D66 (account pools and routing). From M7, quota budgeting and dispatch operate per named **provider slot** (`ProviderSlot`, falling back to `claude:default`, `codex:default`, `agy:default` at `share_pct = 85.0` when no slots are configured). Each slot's `share_pct` (`0.0..=100.0`) sets its effective reserve `1.0 - share_pct / 100.0` and hard ceiling `used_fraction < share_pct / 100.0`; non-default slots require their own per-slot `overflow = off` and clearance attestations; and usage-driven auto-routing selects the eligible slot with the best remaining headroom and expiring-window urgency. See [13-account-pools-and-routing.md](13-account-pools-and-routing.md).

## 9. Fleet size and sessions

| Stage | Legs |
|---|---|
| M1 | one leg, on Claude |
| from M2 | one per family, with at most two allowed to request the card |
| later | add a leg when the queue is empty, priced questions wait and quota is on pace; remove one when the median wait passes 30 minutes [O] (D27) |

- "Quota is on pace" means that the provider that would take the new leg passes the pace rule on every window.
- Session ceilings per provider are in [06-adapters.md](06-adapters.md), section 7: Claude 1 up to 4, Codex 1 up to 2, Antigravity 1 up to 2.
- Each tool's own fan-out is capped, and its subagents count as sessions: "running ten agents in parallel uses quota roughly ten times as fast as running one" [V].
- More than about six legs are not built until priced questions wait beside an idle card for a full day (founding issue, section 13).

## 10. Money

- **The design assumes zero API spend and zero API credits.** The plans appear to include claimable monthly API credits, about $400 in all [V, R]. They are not used. Whether the owner claims them is [Q11](open-questions.md#q11).
- **Paid overflow stays off at all three vendors.** With it on, reaching a limit continues at paid rates instead of stopping [V]. The owner attests this per vendor (D-02), and without the attestation no leg starts.
- **A set API key silently bills an API account** [V]. This is why check 3 comes before every start and not only at installation.
- The harness never buys, spends or consumes anything: no credits, no earned resets, no overage.

## 11. More worked examples

**A plan limit at night.** At 02:10 a Claude leg ends; its stream holds a `limit` event with a reset time of 09:00. Class `QUOTA(09:00)`. The provider becomes `closed` until 09:00 plus a jitter of, say, 3 minutes. The leg's question is `private`; Codex is `open` and cleared, so the question is compiled again for Codex and a leg starts. At 09:03 the supervisor probes Claude: 0 % used on a new window, the line allows 5 %, the provider is `open` again.

**A limit with no reset time.** An `agy` leg ends on a bare 429. The probe shows 0 % left on the weekly bucket and no reset time. Class `QUOTA(null)`. The provider is `closed` for 30 minutes and probed; still nothing: 60 minutes; then 120. PROPOSED: an alert goes out at the third wait.

**A throttle.** A Codex leg ends with `exceeded retry limit, last status: 429 Too Many Requests`. The probe shows 41 % used on the week, under the line. Class `THROTTLE`. The provider is `closed` for 10 minutes and its session limit goes from 2 to 1. The question is not sent to Codex again during those 10 minutes; if Claude is `open`, it moves there. After a day without a throttle the limit returns to 2.

**The cap.** The fourth `build` leg on Codex starts at 31.0 % and ends at 34.5 %: 3.5 points, over the cap of 2. An alert is sent, and no `build` leg starts on Codex until the owner has looked. The owner may raise the cap: the leg may simply have been worth it.

**Everything waits.** Claude is `closed` until 09:00, Codex is `paced` until 06:40, `agy` is `closed` on its five-hour window until 04:15. The supervisor sleeps until 04:15. Two confirmations queued on the card run meanwhile. One alert says that all providers wait and names 04:15.

## 12. What is still to verify

| Doctor item | Bears on |
|---|---|
| D-01 | which windows exist (section 2.1) |
| D-02 | the overflow attestation of check 3 (section 8) |
| D-06, D-07 | where Claude's used fraction and reset time come from (section 3, second OPEN) |
| D-08, D-09 | Codex quota inside a leg; a second Codex leg |
| D-10, D-11 | the `agy` windows; probing while a leg runs |
| D-12 | counting subagents as sessions for `codex` and `agy` |
| D-14 | the session ceilings |
| D-16 | a used fraction and a future reset time for every window: without it the adapter is not enabled |

## 13. A goal with a keeper

Sections 3, 4 and 6 to 8 do not hold for a goal that is started with `hx` in the owner's project and worked on by a keeper ([12](12-strategist-and-owner-loop.md), section 15). There no question is scheduled, and an account is only chosen. This narrows D32, D61, D66 and D67 for such a goal. Reason: the owner asked for a personal alpha made of basic primitives, and a smart model that knows the limits needs no pacing rule.

| Decision | For a goal with a keeper |
|---|---|
| D32, pacing line and cap on early legs | none. Work goes on until an account says that it is used up, then on another account |
| D61, the strategist's share | none. The keeper is a session like any other |
| D66, slots | one account is one slot, whatever the vendor, and any number of sessions may use it at once |
| D67, routing by scores | none. The keeper may name a vendor, an account or a model for a task and for itself; else any account may take it |

**Choice.** Of the open accounts, the one with the fewest running sessions of this goal goes first; then the one with the lowest used part of its fullest window; then the one that has rested longest. There is no limit on the sessions of an account, and none is kept free for the keeper (2026-12-26). The owner: "if it infers I want 10 workers on it, then lesgo I guess". The first real goals had three tasks for three accounts, and two of them waited for more than ten minutes. An account that is used up says so itself.

**What is named waits.** A task for `claude/NAME` waits until an account of that vendor is open for that model, one for `claude-2` until that account is open, and tasks after it go on. When only the owner can open it, the keeper and the owner are told ([12](12-strategist-and-owner-loop.md), section 15.2). The keeper does not wait: while the one that it named for itself cannot be used, any other account serves, so that the owner is always heard.

**After a session.** What the tool reported about its windows is noted on the account. Each tool is asked once, after a session that ended by itself.

| How it ended | The account |
|---|---|
| limit | closed for that model until the reset; without a time, for 10 minutes (PROPOSED) |
| throttle, failure | closed for that model for 10 minutes (PROPOSED) |
| signed out | out of use until the owner connects it again; nothing, if they did so after the session began |
| anything else | as it was |

The other sessions on that account go on, and end by their own limit. One that ends well does not open the account again, and a shorter time does not take the place of a longer one.

**Paid usage.** An account whose vendor says that it would bill usage beyond the plan is not used, and it is asked again until that is off ([06](06-adapters.md#114-the-limits-and-paid-usage)). This is read from the vendor. Before a session the reading must be recent.

**Room on the disk.** Nothing starts above the high watermark of the disk or without a network, as for any goal.
