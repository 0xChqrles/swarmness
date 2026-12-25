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
