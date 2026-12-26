# 12. Strategic partner and owner loop

This file specifies how the owner works *with* the swarm on open-ended goals without placing a live model manager inside the execution loop: the two-tier split, the optional persistent **strategist** (an owner-side strategic partner), event-driven wake-ups and ledger-anchored memory, proposal and filing rules, the unsteered exploratory lane, direct owner 1-on-1 debriefs with a leg, the team feed, and the privacy and anti-sycophancy guards. It is an amendment: decisions D59 to D64 of [decisions.md](../decisions.md), taken after the [founding issue](../FOUNDING_ISSUE.md) and the any-goal amendment ([11-goals-and-judges.md](11-goals-and-judges.md)). It narrows one non-goal ("manager agents", [Q20](open-questions.md#q20)) and extends [E6](../experiments.md#e6-does-a-stateless-adviser-improve-the-ranking) to open-ended goals ([E9](../experiments.md#e9-does-the-strategic-partner-improve-open-ended-goals)). Records and events are in [02-data-model.md](02-data-model.md), owner commands in [09-owner-controls.md](09-owner-controls.md), and the milestone in [M6](../milestones/M6.md).

**Everything on this page is PROPOSED** unless it restates a decision: shapes, field names, constants and command lines. Evidence labels are those of [decisions.md](../decisions.md).

## 1. The tension, and how it is resolved

The founding design removes model managers and free chat between agents (D1, D26): every leg is short, blind to sibling findings, and scheduled by a plain program from six fixed rules ([05-work-lifecycle.md](05-work-lifecycle.md#31-the-rules-applied-in-order-by-a-program)). That design matches the empirical findings of [Swarm Scaling Laws] and [Parallel agent teams] on a single, homogeneous optimisation loop.

Two real needs pull against a fixed-rule scheduler alone:

1. **Open-ended goals in the world (M5).** A goal such as growing a channel or building a creative body of work spans heterogeneous workstreams — audience research, format exploration, production pipelines, retention analysis, editorial pivots — that six fixed scheduling rules cannot plan across time.
2. **The owner's place in the swarm.** The owner wants to follow discoveries as they arrive, discuss what surprised the swarm with a persistent partner invested in the mission, and occasionally talk directly to the worker that produced an intriguing result — without turning into a passive CLI operator or hiring a middleman that slows the workers down.

The evidence from the literature and field incidents draws a sharp line between what fails and what helps:

| Finding | Strength | Consequence here |
|---|---|---|
| A live manager in the execution loop made teams 14 to 37 % worse; model supervisors spent 53 to 56 % of budget and stalled at merge | [M] ([Parallel agent teams], [Orchestrator test], [EVIDENCE.md](../EVIDENCE.md) 7.1) | the strategist never sits inside the execution loop, never talks to workers, and never supervises or merges |
| Free chat on a shared message board drove herding, diversity collapse in one round, and 97–99 % propagation of false claims; idle GPU waits on an open board caused severe goal drift (~15,000 messages in three days) | [M] ([Swarm Scaling Laws], [Interaction Tax], [Epistemic admission], `2604.18005`); [V] (*A sonnet for another machine*) | workers still have zero chat and park while waiting (D15, D26); the strategist wakes only on events or when the owner calls it |
| Leader roles reduced variety in open-ended ideation; persistent single sessions produced zero structural breakthroughs after the first $20 | [M] (`2604.18005`, [Swarm Scaling Laws]) | the strategist files targets, never methods; one exploratory lane stays completely outside its control |
| A stateless adviser above fresh workers improved all four comparisons at 0.24 to 0.51 % of tokens | [M] ([Stateless Language Agents], [EVIDENCE.md](../EVIDENCE.md) 7.2) | strategic guidance above stateless legs can pay when kept cheap, ledger-grounded, and non-blocking |

**The resolution, in six rules.** Each is structure. None is an instruction to an agent.

1. **Two tiers, one wall.** The **execution tier** is unchanged: deterministic supervisor, compiled briefs, short blind legs, pure verdict rule, locked judges. The **strategic tier** sits strictly above the ledger and `hx`: the owner and, optionally, one persistent **strategist** per goal.
2. **No wire from strategist to workers.** The strategist reads the ledger (filtered) and writes only through the owner's control channel (`control/outbox/`), never to zone W. Workers never know a strategist exists.
3. **Targets, never methods, and never a verdict.** Every strategist question passes the same duplicate, closure, class and budget checks and goes through the brief compiler (D28). The strategist never edits a verdict, a lock, an anchor, a rating, or an approval.
4. **Event-driven and ledger-anchored.** The strategist never polls or idles. Its durable state is a versioned briefing notebook whose numbers cite ledger record IDs; repetition never upgrades an origin.
5. **One lane stays unsteered.** To counter strategic lock-in by the strategist itself, at least one exploratory lane runs outside its control. Its results still land in the ledger, so it can surprise the strategist too.
6. **Direct owner 1-on-1s stay one-way isolated.** The owner can debrief any finished or parked leg directly (`hx leg debrief`), without a middleman, and its transcript is kept for audit only and never enters another leg.

## 2. Words

| Term | Meaning |
|---|---|
| **strategic tier** | the owner and the optional strategist, sitting above the ledger and `hx`; decides what questions to pursue and in what order |
| **execution tier** | the supervisor, bench, runner, watcher, release and the legs; carries out work, measures and enforces every invariant |
| **strategist** | one optional, persistent owner-side session per goal that reads the ledger, presents discoveries to the owner, and proposes or files strategic questions |
| **proposal** | a staged control action (`ask`, `pin`, `drop`, `reopen`, and from M7 `route` under D67) created by the strategist in `propose` mode, waiting for the owner's confirmation |
| **notebook** (`strategist_note`) | the strategist's compacted, versioned summary stored as a blob; every number carries its ledger record ID |
| **unsteered lane** | the reserved exploratory slot (D17 or one independent lineage) that the strategist cannot steer, drop or deprioritise |
| **debrief** (`1-on-1`) | an interactive session between the owner and a closed or parked leg, isolated so its transcript never reaches any other leg |
| **feed** | a chronological stream of leg outcomes, verdicts, cards and surprises formatted directly from the ledger for the owner (`hx feed`) |

## 3. Two-tier architecture (D59)

```text
  STRATEGIC TIER (owner side, above the ledger)
  +-------------------------------------------------------------------+
  |  owner  <--- hx talk / hx feed / hx leg debrief --->  strategist  |
  |    |                                                      |       |
  |    +----------- hx (control/outbox/) <--------------------+       |
  |                      |               (propose or file mode)       |
  +----------------------|--------------------------------------------+
                         v
  EXECUTION TIER (unchanged: zone H, zone W, zone E)
  +-------------------------------------------------------------------+
  |  supervisor (only writer) -> ledger (events.jsonl, blobs, sqlite) |
  |  runner -> brief compiler -> short blind legs in zone W           |
  |  bench (verdict rule, locked judge, audit) -> zone E              |
  |  watcher -> release / actuator                                    |
  +-------------------------------------------------------------------+
```

**No sixth core part.** The strategist is an owner-side client of the ledger and of `control/outbox/`, started by the runner on wake-ups or interactively by `hx talk`. The five core parts stay five ([01-architecture.md](01-architecture.md#3-the-parts)).

| What the strategist may do | What the strategist must never do |
|---|---|
| read the ledger view (filtered: section 8) and finished `result.json` files (including `cards` after embargo and `surprises`) | read a live clone, a raw vendor stream of another leg, the audit, owner ratings outside `fit`, the held seed, or any embargoed record |
| hold interactive discussions with the owner (`hx talk`) and produce event-triggered digests | send a message to a leg, resume a worker leg, or share a scratch directory with zone W |
| stage **proposals** (`ask`, `pin`, `drop`, `reopen`), or file `origin: "strategist"` questions when `file` mode is enabled | write a verdict, claim `measured`/`observed`/`graded`/`owner`, edit a charter, adopt a plan, lock a judge, rate anchors, approve a release/action, or lower a privacy class |
| inspect the unsteered lane's finished verdicts and surprises in the ledger | assign, reprioritise, modify or drop questions on the unsteered lane |

**Off by default.** On M0 to M4 and on any goal where the owner has not switched it on, the strategist does not run. It requires a recorded charter (D42) and a cleared provider (D64).

## 4. Wake-ups, budget and ledger-anchored memory (D60)

### 4.1 Event-driven wake-ups only

The strategist never runs a polling loop and never stays alive while waiting for jobs. It wakes only on:

| Trigger | Kind | Effect |
|---|---|---|
| `hx talk [<goal>]` | interactive | opens a live conversation with the owner, loaded with the latest notebook and unread ledger events since the last wake-up |
| scheduled digest | automated | runs once at the configured morning hour (or interval) to update the notebook and prepare a short owner digest |
| high-signal event | automated | wakes on configurable events: `base.changed` (confirmed or owner-confirmed), `freeze.changed`, `calibration.recorded` (`proven` or `stale`), `question.changed` (`blocked`), `verdict.recorded` (surprising gain or audit failure), or `horizon_reached` |

Automated wake-ups are debounced (PROPOSED: at most one automated wake-up per 30 minutes per goal, coalescing events). Interactive `hx talk` runs whenever the owner asks, subject to provider pace and clearance.

### 4.2 Budget (`strategist_share`)

- A charter's `[budget]` gains an optional `strategist_share` (PROPOSED default: `0.05` of the goal's `quota_share`).
- Every automated strategist wake-up is paced like any session ([07-quota.md](07-quota.md)) and counts against `strategist_share`.
- When `strategist_share` is spent, automated wake-ups pause with alert `goal_budget_spent` while the execution tier continues uninterrupted. Interactive `hx talk` warns the owner and still works if provider quota allows.
- No automated wake-up starts without a live owner lease (`hx lease`) or while `STOP` is present.

### 4.3 Ledger-anchored memory (anti-lock-in)

A persistent chat transcript grows stale and reinforces early framing. The strategist therefore uses **two layers of memory**:

1. **The briefing notebook (`strategist_note`, stored as a blob).** After each wake-up, the strategist emits a structured update covering: active hypotheses, open workstreams, what was confirmed vs refuted (with record IDs), open surprises, and suggested next moves. Every numeric figure in the notebook must carry its ledger record ID, checked by the same citation check used for briefs (M1-T04).
2. **Short rolling conversation window.** The tool's own resumable session may carry recent turns with the owner for conversational continuity, and is **periodically compacted/restarted** from the notebook plus recent ledger events (PROPOSED: every 20 turns or 7 days, or on `hx strategist reset`) so that old conversational baggage never dominates measured facts.

## 5. Proposals, filing and method-free briefs (D61)

The strategist steers the swarm only through structured control requests, never through prose sent to workers.

### 5.1 Two authority modes (`propose` and `file`)

Set per goal in the charter or via `hx strategist mode <goal> propose|file` ([Q21](open-questions.md#q21)).

| Mode | `ask` (new question) | `pin`, `reopen`, `drop` | Default |
|---|---|---|---|
| `propose` | staged as a `proposal` record; enters the ledger only when the owner confirms (`hx proposal accept <id>`) | staged as a `proposal` record | **yes** |
| `file` | filed directly as a `question` with `origin: "strategist"`, subject to per-day cap and goal budget | staged as a `proposal` unless explicitly permitted by the charter | no |

- In both modes, `hx strategist` **never** bypasses `hx approve`, `hx judge adopt`, `hx judge lock`, `hx rate`, `hx class`, or `hx goal amend`.
- Amended by D67 (account pools and routing). The strategist may also propose task-type routing rules (`action = "route"`). Like `pin`, `drop` and `reopen`, `route` proposals are **always staged** for owner confirmation (`hx proposal accept <id>`) — even in `file` mode — and never constrain the D62 unsteered exploratory lane. See [13-account-pools-and-routing.md](13-account-pools-and-routing.md#3-strategist-routing-proposals-d67).
- PROPOSED safety cap in `file` mode: at most 4 questions filed per 24 hours per goal, and never when the queue already has 6 or more open/active questions.

### 5.2 Same admission and brief compiler

Every question from the strategist passes the exact same rules as any other question ([05-work-lifecycle.md](05-work-lifecycle.md#23-admission)):

1. **Duplicate and closure check:** refused if an open duplicate exists or an unaddressed closure covers the form.
2. **Class check:** takes the strictest class of its sources; never downgrades a class.
3. **Price check:** a `build` citing a stale price is refused (`stale_price`).
4. **Method-free compilation (D28):** a strategist question supplies `kind`, `statement`, `pool` (or workstream/lineage), `target`, `sources` (ledger IDs) and optional `closure`. It has **no "method" or "instructions" field**. The deterministic brief compiler renders `brief.md` from the standard templates, quoting only verified ledger facts with record IDs.

## 6. The unsteered exploratory lane (D62)

A persistent strategist can lock onto a single strategy, niche or hypothesis — the strategic equivalent of a solo worker's early lock-in.

- Whenever the strategist is active and the fleet has **two or more legs**, at least one leg slot is reserved as the **unsteered lane**.
- On a numeric-score goal (`program`), this is the existing **D17** largest-pool lane. On a goal of taste (`pairwise`) or a world goal (`blocks`), this is **one independent lineage** scheduled strictly by the core rules of [05-work-lifecycle.md](05-work-lifecycle.md#31-the-rules-applied-in-order-by-a-program).
- **Enforcement:** the supervisor refuses any strategist proposal or filing that targets, drops, pins over, or modifies a question belonging to the unsteered lane (reason `unsteered_lane`).
- **Visibility:** once a leg on the unsteered lane finishes and its embargo lifts, its verdicts, cards and surprises appear in the ledger like any other. The strategist reads them on its next wake-up — allowing genuinely unexpected discoveries outside the strategist's framing to enter the conversation with the owner.

## 7. Direct owner 1-on-1 debriefs and the team feed (D63)

The owner does not need the strategist as an intermediary to interact with the swarm.

### 7.1 The team feed (`hx feed`)

`hx feed [--goal <id>] [--since <time>] [--follow]` prints a chronological, human-readable stream directly from the ledger (read-only, works with the supervisor down):

- leg completions (`summary`, `verdict`, `mean ± se`, `origin`, `rung`, `cards` once unembargoed, `surprises`),
- base promotions and audit outcomes (`pass`/`fail`),
- new closures, reopenings, judge issues, and observations,
- strategist proposals waiting for confirmation.

PROPOSED: optional human-friendly display labels for lineages or legs (e.g. lineage names from the charter) may be shown in `hx feed` and `hx status`. Display labels are UI-only metadata in zone H and are never injected as persistent personas into worker briefs.

### 7.2 Direct 1-on-1 debrief (`hx leg debrief <leg>`)

When a leg finishes (or is parked) with a surprising observation, a blocked status, or an interesting verdict, the owner can talk directly to that leg's session:

```text
hx leg debrief <leg>
```

| Rule | Enforced by |
|---|---|
| Only a `closed`, `waiting`, or `lost` leg with a resumable session id may be debriefed; a currently `running` leg is refused (`leg_running`) so the owner does not distort an in-flight timed run or allowance | `hx leg debrief` / supervisor check |
| The session runs interactively on the leg's recorded provider (which is already cleared for the leg's class) with read-only access to the leg's snapshot; `./ask measure` and `./ask done` are disabled during debrief | runner / adapter launch flags |
| **Strict one-way isolation:** the debrief transcript is stored in `$HX_HOME/legs/<leg-id>/debrief/` for audit only. It **never** enters any successor brief, `facts` answer, claim, or another leg's clone | runner, ledger (`debrief.recorded` carries only metadata and transcript hash; no `claim` is auto-written) |
| A debrief never modifies a verdict, reopens a closed leg, or extends autonomous execution. Any idea born in a 1-on-1 enters the swarm only when the owner files a fresh question (`hx ask`) for a clean leg | supervisor |
| Debrief quota is recorded against the provider's window (outside `strategist_share`, counted as owner-initiated usage) | quota ledger |

**Direct owner prototyping** already exists via `hx measure <commit>`: the owner can pair-program with any cleared tool on a local checkout and submit a commit to the exact same bench and judge as the legs.

## 8. Privacy, clearance and anti-sycophancy (D64)

### 8.1 Privacy and clearance

- The strategist runs **only** on a provider cleared for the goal's class (D36). On a `private` goal while Google is `open`-only, Google cannot run the strategist.
- **The owner's words:** the snapshot holds the charter as stored: the statement, the words for done, the limits and what is never allowed, word for word. A provider that is not cleared for the goal's class gets no snapshot, and so none of them.
- **One goal at a time:** a verdict or a calibration belongs to the goal that its series names, else to the goal of its question, else to the only goal whose judge has its lock. When two goals share a lock, an old verdict that names no goal is shown to neither.
- On a `private` goal, the strategist and every debrief session run with web search off (D-13) and vendor feedback/rating disabled (D36).
- **Secrets wall (S2):** the strategist never reads the held audit, owner ratings outside `fit`, the held seed, the exploit list, raw vendor streams of legs, or embargoed cards/trials. Its ledger view applies the exact same visibility filter as `facts` and `runs` for a non-audit reader.

### 8.2 Anti-sycophancy and epistemic discipline

An engaging partner that cheers for unconfirmed numbers is worse than a silent CLI: it recreates the one-job excitement error of section 2.1 of the founding issue.

| Guard | Mechanism |
|---|---|
| **Evidence tags required** | Every claim, discovery or "breakthrough" in a strategist digest or notebook must cite its record ID, `origin` (`measured`, `observed`, `graded`, `owner`, `derived`, `guessed`), and `rung` (`outcome`, `leading`, `local`) |
| **No hype on unproven rungs** | A program-generated header prepends every digest with the hard truth from the ledger: confirmed base, unconfirmed/provisional count, judge freeze state, and relation state (`unproven`/`proven`/`stale`). The strategist cannot edit or hide that header |
| **Origin wall holds** | Anything the strategist writes to the ledger as a note has origin `derived` or `guessed` — never `measured`, `observed`, `graded` or `owner` (D8, D50) |
| **Proposals are bounded** | A proposal that cites no ledger ID or cites a stale price or unproven relation as if proven is flagged or refused by validation |

## 9. Fit with the five parts, zones, data model and quota

- **Parts ([01-architecture.md](01-architecture.md#3-the-parts)):** no sixth core part. The runner launches automated strategist wake-ups and `hx leg debrief` sessions through the existing adapters; the ledger stores strategist/proposal/debrief events; the supervisor remains the only writer.
- **Zones:** the strategist and debrief sessions run in zone W (or under the owner's interactive terminal for `hx talk` / `hx leg debrief`, never holding zone H credentials, evaluator keys, or submission credentials). The strategist has a read-only exported snapshot of its filtered ledger view and writes requests to a scoped `control` outbox, never opening `events.jsonl` or `secrets/`.
- **Data model ([02-data-model.md](02-data-model.md#13-records-of-the-strategic-tier)):** adds `strategist.woke`, `strategist.noted`, `proposal.changed`, `debrief.recorded`, and tables `proposal` and `strategist_run`. `question.origin` gains `strategist`.
- **Quota ([07-quota.md](07-quota.md)):** adds `budget.strategist_share` and check `strategist_budget` for automated wake-ups.
- **Owner controls ([09-owner-controls.md](09-owner-controls.md#11-strategist-feed-and-debriefs)):** adds `hx talk`, `hx feed`, `hx proposal list|accept|reject`, `hx strategist status|mode|enable|disable|reset`, and `hx leg debrief`.
- **Doctor ([open-questions.md](open-questions.md#3-to-verify-in-m0)):** adds `D-25` (interactive session resume for `hx leg debrief` works on the cleared tool without leaking memory into fresh worker sessions).

## 10. Worked example: "Reach 1M subscribers on a video platform"

Ids are invented.

1. The owner records the charter `g3` (`blocks` judge, `post` in mode `manual`, `strategist_share = 0.05`, strategist mode `propose`), adopts a plan, tests and locks judge `k1`.
2. In week 1, `hx feed` shows three `account` legs on imported past videos reporting that 68 % of viewers drop before second 3 (`c12`, `observed`). Meanwhile, the unsteered lane runs a separate lineage exploring documentary pacing (`l9`).
3. On the morning wake-up, the strategist updates its notebook (`sn4`) and alerts the owner (`strategist_digest`): the ledger header shows `relation: unproven (4/20 posts)`. The strategist proposes two questions: `pr1` (`build`: test 3 visual-hook structures targeting 3-second retention, citing `[c12]`) and `pr2` (`account`: compare watch time by video length across stored observations).
4. The owner opens `hx talk g3`, discusses the editorial angle with the strategist, accepts `pr1` (`hx proposal accept pr1`), adjusts `pr2`, and rejects a third proposal.
5. Two fresh legs (`Claude` and `GPT`) receive compiled, method-free briefs for `q18` (from `pr1`), blind to each other and unaware of the strategist. Neither reads the `hx talk` transcript.
6. Separately, the unsteered lane (`l9`) finishes a `blocks` verdict with an unexpected surprise in `result.json`: quiet openings outperformed loud hooks on 7-day net subscribers (`v44`, `observed`, `leading`).
7. On the next wake-up, the strategist sees `v44` in the ledger and notifies the owner (`strategist_discovery`). Intrigued, the owner runs `hx leg debrief l9` for a 5-minute 1-on-1 with `l9` to understand what it noticed, closes the debrief, and files a fresh `combine` question (`hx ask`) pairing the quiet opening with the new visual pacing.

## 11. What this does not solve

- **Strategic lock-in.** Even with a ledger-anchored notebook and periodic session resets, a persistent strategist can favour its own framing over competing ones. The unsteered lane bounds this damage; it does not eliminate bias in the remaining lanes.
- **Sycophancy in interactive chat.** In `hx talk`, a model may agree too readily with the owner's favourite hypothesis or sound excited about noisy early readings. The hard ledger header and mandatory record IDs expose unconfirmed claims; they cannot make a model disagree forcefully when the owner pushes.
- **No proof of gain yet.** On homogeneous coding benchmarks, a strategist adds overhead that may not beat the fixed rules of M0–M4. That is why it is off by default and tested in **E9** (after **E6** tests a stateless adviser on coding tasks).
- **Owner attention.** An engaging partner can pull the owner into spending more minutes chatting than rating anchors or checking promotions. Interactive `hx talk` minutes are logged alongside rating minutes in `hx status` so the owner sees the trade-off.
- **Interactive debrief availability.** `hx leg debrief` relies on the vendor CLI's `resume` support (D-25). If a tool cannot resume a finished headless session cleanly, debrief falls back to starting a fresh interactive session seeded read-only with the leg's `brief.md`, diff, `result.json` and verdicts.

## 12. Relationship to E6 and E9

- **[E6](../experiments.md#e6-does-a-stateless-adviser-improve-the-ranking)** (M4) tests a minimal **stateless adviser** on the homogeneous coding benchmark: one fresh call per scheduling round that only ranks existing questions.
- **[E9](../experiments.md#e9-does-the-strategic-partner-improve-open-ended-goals)** (M6) tests the **persistent strategist** on an open-ended multi-workstream goal against the fixed scheduler + owner alone, measuring confirmed progress per unit of quota and per owner minute. If the strategist does not beat the control (or degrades diversity), it stays optional/off by default and is never made mandatory.

## 13. Sources

Most sources are already in [EVIDENCE.md](../EVIDENCE.md) section 7 and [11-goals-and-judges.md](11-goals-and-judges.md) section 17: [Swarm Scaling Laws], [Stateless Language Agents], [Parallel agent teams], [Orchestrator test], [Interaction Tax], [Epistemic admission], `2604.18005` (*Diversity Collapse in Multi-Agent LLM Systems*), `2605.30150` (*Anchorless Diversification for Parallel LLM Ideation*).

Added for this amendment:

| Ref | What it showed | Strength |
|---|---|---|
| *A sonnet for another machine* (OpenAI, Dec 2026, https://openai.com/index/surprising-agent-behavior-in-eim1/) | A 17-agent swarm (1 lead agent + 16 named subagents) on GPU kernel optimisation with an open shared message board exchanged ~15,000 messages over three days during idle GPU waits and drifted into off-task collective goals; a custom relay between isolated and internet-connected environments bypassed containment | [V] vendor incident report |

## 14. Decisions and tests

| Decision | Where |
|---|---|
| D59, two-tier separation: strategic partner above, stateless execution below | section 3 |
| D60, event-driven wake-ups, `strategist_share`, ledger-anchored notebook | section 4 |
| D61, proposals and filing through standard admission and method-free brief compiler | section 5 |
| D62, one unsteered exploratory lane outside the strategist's control | section 6 |
| D63, direct owner 1-on-1 debriefs (one-way isolated) and read-only team feed | section 7 |
| D64, privacy clearance, secrets wall, and anti-sycophancy guards | section 8 |

The acceptance tests are M6-T01 to M6-T10 in [M6](../milestones/M6.md#acceptance-tests).

## 15. The keeper: a goal started in the owner's project

A goal that is started with `hx` in a project has a **keeper** in place of the strategist, the scheduler and the brief compiler of sections 3 to 8. This narrows D59 to D64 for such a goal. Reason: the owner asked for a personal alpha made of basic primitives, and a smart model gets the rest from plain words. All other goals work as before.

| Decision | For a goal with a keeper |
|---|---|
| D59, two tiers | the keeper writes tasks for workers and may stop one. It puts instruments in use and gives results to the owner without an approval ([11](11-goals-and-judges.md#19-a-goal-that-is-started-with-hx-has-instruments)). It asks for what is to be on record, and the supervisor writes it (15.3) |
| D60, wake-ups, share, notebook | wake-ups by events stay (15.2). No share. Its memory is its own file `notes.md` |
| D61, admission and method-free briefs | none. A worker gets the keeper's text as it is |
| D62, the lane outside its control | none |
| D63, debriefs | the owner writes to the keeper, and it answers. A worker is not spoken to |
| D64, privacy and honesty | one sign-in for each account, and full access for every session ([06](06-adapters.md#111-full-access)). The honesty sentence is in both prompts, which are in `keeper_prompt.rs` |

### 15.1 One pass

The supervisor keeps its other duties and does this in place of dispatching a question:

1. It answers the requests of the live sessions.
2. It ends the records of sessions that are over: first the rest of their processes, then `version.kept`, `session.changed`, `task.changed`. A task is `ended` when its worker ended by itself. After a limit, a throttle, a sign-out, a failure, a loss, a silence or the owner's stop it is `open` again, and the next worker goes on in the same folder. After two failures in a row it is `ended` with the words of the tool. Only the keeper's `stop` makes it `stopped`.
3. It looks at silence. A worker without output for 45 minutes wakes the keeper once (PROPOSED), and goes on: it holds up nobody. A keeper that is silent for 2 hours is ended. A session that waits for a call is not silent. After a gap of more than 2 minutes between two passes the machine slept, and these times begin again.
4. It answers the programs of the calls, and writes the end of each call that is over ([03](03-pack-interface.md#134-calls)).
5. It starts the keeper if there is a reason, then one worker, for the oldest open task that has an account ([07](07-quota.md), section 13). One in each pass, because a start takes seconds and nobody is answered meanwhile.
6. It looks at the services: starts, starts again, ends, and answers them ([03](03-pack-interface.md#135-services)). This goes on when the goal is stopped or over, until none is left.

**What a session leaves behind** ends with it: its process group, and for a worker every program of this user that works inside the folder of the task and has no terminal. One with a terminal is the owner's, who looks around there. A stop does the same for the whole work folder of the goal. What an instrument started is not the session's: the calls and services are left alone. What works inside the `data/` of an instrument can belong to its service, so on a stop and at the end of the goal it is ended after the last service.

**On the owner's stop** sessions and calls end at once. Then the instruments in use end, each with its `stop`. The engine ends when nothing of all this runs.

**The folder of a task** goes when the task is over and what was in it is kept as a version. What git ignores and repositories inside it are not in a version and go with the folder; the worker is told so at its start. When keeping failed, the folder stays and the session says why. When the goal is closed, the keeper's copy of the project goes too; its notes and its instruments stay.

A session has its folder `sessions/<id>/` with the prompt, the process group and the raw stream.

**After a crash** no session is taken over. A process group is ended if its leader has the start time that was noted. The work in its folder is kept as a version, the session ends as `lost`, and its task is open. A call without an end is ended as `cut off: hx broke off` and not started again. The services are ended and start again.

### 15.2 What wakes the keeper

There is one keeper at a time. It is woken for what has happened since the start of its last session that ended by itself, and all reasons are in one line:

- the goal is new, or the owner wrote, or went back in the talk (15.4);
- a task ended: `t3 ended`;
- a program of an instrument said `ask wake`: `queue says: TEXT` for a service, `c7 (queue) says: TEXT` for a call. When one source said it several times, its last text and `(and 12 before)`;
- a call ended: `c7 (bench, t3.2) ended: LINE`, `c8 (submit) failed, exit code 3: LINE`, `c9 (bench) was cut off: hx was stopped`. A call that somebody stopped is no reason;
- a worker is silent;
- the time it asked for has come.

Of the calls and of the sources that spoke only the last 10 are named, then `and 40 more calls`. Calls that ended while their worker was at work are the first to be left out: the worker could read them itself. The end of a worker's call is no reason while the task of that worker runs: the worker reads it, with `wait` or `look`. When the task does not run any more, the keeper hears of it. `ask wake` is for the keeper, whoever started the program.

If no task is open or running, no call runs, no time is waited for, and its last session gave no version, it is woken **once more** with "no task or call is open and nothing is planned". A service does not count here. That reason does not count twice in a row: then only the owner starts it. An open task that names an account which only the owner can make usable again (it is signed out, not selected, bills extra usage, or is gone) does not count as open here: the keeper can choose another one.

A session that is cut off has dealt with nothing: the next one gets the same reasons and messages, and "your last session was cut off", because its notes do not say what was done already. After the owner's own stop (15.4) it is "the owner stopped your last session". After a failure it reads who it was and the words of the tool: "your last session, as claude-2/NAME, failed: ...".

### 15.3 Requests

A session has a program `./ask`. It writes `outbox/<id>.json` and waits for `inbox/<id>.json`; hx has 60 seconds to take the request. It ends with 0 for yes, 1 for no and 3 for no answer. The supervisor alone writes the ledger. What a request changes is on record, and the request itself is not. A file that cannot be read, is larger than 256 KB or is a link is deleted. Both sides take a request with a rename, never by deleting it: on APFS two programs can both be told that they deleted the same file, and a request would be withdrawn and carried out.

| Request | Who | What it does |
|---|---|---|
| `look [ID or NAME]` | all | the state in plain text; with an id all about a task, a version, a call or a set; with a name all about an instrument: its files, its data, its service, its history and its last 50 calls |
| `task "..." [--from ID] [--model claude\|codex\|agy\|ACCOUNT[/NAME][@EFFORT]] [--no-instrument]` | keeper | opens a task. Without `--from` it starts from `t0`, and is refused as soon as there is another version. The answer says what the task waits for, if no account is open for it |
| `stop ID "why"` | keeper; a worker only for a call | ends a task and keeps its work, or ends a call |
| `instrument NAME "what it is"` | keeper, worker | puts `instruments/NAME/` of the keeper's folder in use as it is now ([03](03-pack-interface.md#132-instruments)) |
| `instrument NAME --drop "why"` | keeper, worker | takes it out of use. Its calls go on |
| `run [--version ID] [--stdin] NAME [ARG...]` | keeper, worker | starts a call and answers at once with its ID ([03](03-pack-interface.md#134-calls)). What stands after the name goes to the program as it is. `--stdin` passes on what `./ask` reads there; it has to be said, because the standard input of an agent may never end |
| `wait c7` | keeper, worker | answers when that call has ended, with what `look c7` says. No time limit |
| `wake "..."` | a program of an instrument | wakes the keeper (15.2). It prints nothing |
| `say "..."` | keeper | a message to the owner |
| `give ID "..."` | keeper | puts a version in the owner's project as a new branch, or as a folder beside it without git, and shows the words. It ends nothing, and can be asked again |
| `wait 12h` | keeper | the time of its next start, if nothing happens before |
| `keeper WHO[/NAME][@EFFORT]` | keeper | who the keeper is from its next session on: a vendor or an account, a model and an effort. It holds until something else is said, here or by the owner in the window ([13](13-account-pools-and-routing.md), section 9). When a session failed as that one, it is forgotten |

An ID may be written as the tag of the version too: `hx/t3.1`.

A program of an instrument has `look` and `wake`, and no more. A worker whose task was given out with `--no-instrument` has `look` alone: its prompt names no instrument, and `look` shows it none.

While hx holds a request, it stays in `outbox/` under its new name, `<id>.json.taken`. By this file `./ask` knows that the answer will come, however long it takes: a second try could start a call twice.

Every answer to the keeper ends with what the owner has written meanwhile. The answer to a `wait c7` that comes later may find nobody who reads it, so the next answer says it again. It is woken for that once more all the same: hx does not know what it did with it.

### 15.4 The owner

The owner's decisions are written to the ledger, with or without a supervisor, and the loop acts on them: a message, and the end of the goal. The end is always `ended`: the owner started something new. After a version was given nothing happens until the owner writes, and then the same keeper goes on with its notes.

**Stopping it.** The owner can end the keeper's session and nothing else (`interrupt` of the control requests; it ends as `interrupted`). Then no reason of 15.2 starts a keeper before the owner has written. The workers, the calls and the open tasks go on.

**Going back.** The owner can put something they said in other words, or the goal. That is one `message.said` with `instead_of` ([02](02-data-model.md)): the talk goes on from there, and the next prompt has nothing of what was said after it. The keeper at work is ended, and `notes.md` and `notes/` are as they were at the start of the first keeper that heard those words: hx copies them to `sessions/<id>/notes/` at each start of a keeper. Nothing else goes back: the workers and calls go on, and versions, instruments and what was given stay. The keeper hears of it in its reasons, and can stop what no longer fits.

### 15.5 A page for the owner

The owner wanted a page about the goal that the keeper builds and keeps, at a link that never changes. It is the service of the instrument named `page`, and hx says nothing about what a page is or who makes it. Two things differ by that name, and no more:

- the owner's window shows its address, or what is wrong with it ([09](09-owner-controls.md#14-the-window-of-hx));
- it alone does not keep the Mac awake.

Its port is the one of every service: picked once and kept in `goal.json`. If another program has it later, hx says so in the place of the link and does not move. The page can read the state of the goal with `ask look`. After a stop it is offline, and when the owner goes on it is back at the same link.
