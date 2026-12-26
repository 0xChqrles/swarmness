# 10. Risks and terms

This file specifies what the design owes to the vendors' terms and to its own risks: what each vendor's terms say and do not say about unattended use, the design rules that follow with the part that enforces each, the decisions that remain the owner's, and the risk table with the mitigation and the part that owns it. It elaborates sections 4.2 and 16 of the [founding issue](../FOUNDING_ISSUE.md), with its sections 13 and 17, and sections 4, 8 and 12 of the [evidence appendix](../EVIDENCE.md).

**What this file is not.** It is not legal advice and not a statement that the planned use is permitted. The founding issue does not claim that the terms permit round-the-clock use, and no file in this repository may claim it. The design reduces the uncertainty and does not remove it. The residual risk is the owner's.

**How the terms were read.** The vendor pages were read on 2026-12-24. They are mostly undated, and several were read through a summarising fetch, so quotations may not be exact to the letter ([EVIDENCE.md](../EVIDENCE.md), section 1). The quotations below are the ones the evidence appendix gives. Before relying on one, read the page.

## 1. What the terms say

### 1.1 Google (Antigravity)

Google is explicit.

| | Text [V] |
|---|---|
| Permitted | "running the unmodified Antigravity harness through its supported interfaces—such as ... calling it as a tool or subagent from another harness, using the Antigravity CLI in headless mode ...—is permitted." |
| Prohibited | its tokens in other software; "repurposing the Antigravity harness to act as a raw model proxy for an external agent loop or inference backend"; "sharing, pooling, or reselling individual entitlements across multiple users" |
| Sanction | "suspension of your Antigravity access with an appeal path" |
| Data | "We use Interactions to evaluate, develop, and improve Google and Alphabet research, products, services and machine learning technologies... Google employees and contractors may access, view, review and use Interactions. Please don't submit confidential information" |

- A Google collaborator confirmed in an issue thread that a coordinating agent delegating to parallel unmodified workers for one user fits the terms [R].
- With the telemetry setting off, Google "still uses your data to provide the service, process any feedback and help keep Antigravity safe". No official text found says plainly that off means no training.
- A separate pilot for use in other apps logs prompts and code. It is not used.

The open point with Google is not automation. It is confidentiality, which is why this family starts as `open` only (D36).

### 1.2 Anthropic (Claude Code)

Anthropic documents the mechanism and leaves the volume undefined.

| | Text [V] |
|---|---|
| Consumer terms, prohibited | access "through automated or non-human means, whether through a bot, script, or otherwise", "except when you are accessing our Services via an Anthropic API Key or where we otherwise explicitly permit it"; sharing account credentials |
| Documented on a plan sign-in | headless `claude -p`; a one-year token for scripts and CI (`claude setup-token`); parallel agents |
| Claude Code legal page, not restricted | "an end user from signing in to the unmodified Claude Code binary with their own Claude subscription" |
| Same page, on limits | "Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, individual usage of Claude Code and the Agent SDK" |
| Same page, on enforcement | Anthropic "reserves the right to take measures to enforce these restrictions and may do so without prior notice" |
| Same page, on third parties | third-party developers may not "route requests through Free, Pro, Max, or Ultra plan credentials on behalf of their users" |
| Usage policy | bars creating multiple accounts to circumvent guardrails |
| Data | a training switch; with it off, not used for training and kept 30 days. The `/feedback` command sends the conversation, which is then kept 5 years |

**Not found:** any text that defines "ordinary", or that addresses round-the-clock or multi-session use by one person.

### 1.3 OpenAI (Codex)

OpenAI documents the mechanism and recommends API keys for automation.

| | Text [V] |
|---|---|
| Terms of use, prohibited | to "automatically or programmatically extract data or Output"; to "circumvent any rate limits or restrictions or bypass any protective measures"; sharing account credentials |
| Documentation, on automation | "The right way to authenticate automation is with an API key. Use this guide only if you specifically need to run the workflow as your Codex account." |
| Documentation, on account sign-in | the non-interactive page names "users who need ChatGPT/Codex rate limits instead of API key usage" as a case for account sign-in on trusted private runners |
| Plan matrix | lists "Codex SDK, `codex exec`, and scriptable workflows" |
| Sign-in file | "Use one `auth.json` per runner or per serialized workflow stream. Do not share the same file across concurrent jobs or multiple machines" |
| Data | Settings > Data controls > "Improve the model for everyone" also covers Codex on personal accounts. Rating an answer can release that whole conversation for training. No retention period for the plan was found |

**Not found:** anything that reconciles the first clause with the documented feature, and anything on unattended or multi-session use.

### 1.4 Side by side

| | Google | Anthropic | OpenAI |
|---|---|---|---|
| Headless use of the official tool on a plan | permitted in the terms | documented | documented, as a plan feature |
| Called from another harness | permitted in the terms | not addressed | not addressed |
| Round-the-clock use by one person | not addressed as such | not addressed; "ordinary, individual usage" is undefined | not addressed |
| Several sessions at once | all sessions draw on one personal pool [R] | parallel agents are documented; volume undefined | not addressed; throttling reported at 2 to 5 streams [R] |
| Tokens in other software, a raw model proxy | prohibited | plan credentials may not be routed by third parties | credentials may not be shared |
| Pooling or several accounts | prohibited | prohibited where it circumvents guardrails | sharing prohibited |
| Stated sanction | suspension of Antigravity access, with an appeal path | measures "without prior notice" | none recorded in the research |
| Confidentiality on the plan | staff may view; "don't submit confidential information" | training switch; 30 days kept | training switch; no retention period found |

## 2. The design rules that follow

Each rule is enforced by a program, not by a brief.

| # | Rule | Why | Enforced by | Checked by |
|---|---|---|---|---|
| 1 | Only the vendors' official, unmodified tools run a model. Each keeps its own agent loop | Google permits exactly this and prohibits the alternatives; Anthropic's page speaks of the unmodified binary | adapters ([06](06-adapters.md), section 1) | pinned version and hash; `hx doctor` |
| 2 | No token extraction. The harness never reads, copies or forwards a sign-in | Google prohibits its tokens in other software; Anthropic bars routing plan credentials | adapters; the worker zone holds the sign-ins and the harness never reads them ([01](01-architecture.md)) | code review; no credential appears in the ledger |
| 3 | No scraping of web apps and no model client of our own | the terms bar automated access outside what is permitted; the official tools are the permitted route | non-goal of the founding issue, section 3 | a pull request adding one needs a change to the founding issue |
| 4 | No raw model proxy: the harness never puts its own loop behind a plan sign-in | Google names it; open agent tools that do this appear to be ruled out for Google and Anthropic | adapters | same |
| 5 | One account per vendor, one human owner. No pooling, no rotation, no second account | all three terms | deployment; the lease names a person as answerable | [Q1](open-questions.md#q1), [Q2](open-questions.md#q2) |
| 6 | A limit is waited out, never worked around | OpenAI prohibits circumventing rate limits; rotation is excluded by rule 5 | runner ([07](07-quota.md), sections 5 and 6) | M1-T01a to M1-T01c |
| 7 | A small fleet, paced with a reserve | limits "assume ordinary, individual usage"; "a single burst of heavy activity ... can exhaust the weekly allowance" | runner ([07](07-quota.md), sections 3 and 9) | M1-T03 |
| 8 | Paid overflow off, and no API-key variable near a leg | a key or usage credits turn a wait into a bill | adapter `preflight`; the owner's attestation | D-02, D-18, M1-T01k |
| 9 | Legs start only under a lease the owner must renew | it keeps a person answerable and stops a forgotten swarm | runner ([09](09-owner-controls.md), section 4) | M1-T03 |
| 10 | A stop switch that works without the supervisor | the owner can end everything within 30 seconds | supervisor; the `STOP` file | M1-T02 |
| 11 | Any family is replaceable; the harness runs on two if one is lost | a vendor may restrict or suspend without notice | ledger and runner: all state in files (D7) | M2-T02 |
| 12 | The harness never signs in by itself | a lost sign-in is the owner's to restore | adapters: class `AUTH` disables the provider | M1-T01i |
| 13 | One Codex sign-in, used serially, on one machine. Jobs travel to the evaluator host; sign-ins never do | OpenAI's warning about the sign-in file (D4) | adapters; bench | D-03, D-09 |
| 14 | Nothing confidential goes to a vendor that is not cleared for it | Google's own wording; the retention and feedback terms of the others | runner and release ([08](08-privacy-and-release.md)) | M2-T03 |
| 15 | No feedback command and no rating, by a leg or by the owner in a session that touched private work | both can release a conversation | adapters; the owner | |
| 16 | No vendor cloud mode, no third-party models inside a tool, no pilot programmes | each has other data or quota terms | adapters ([06](06-adapters.md), sections 5 and 6) | |
| 17 | If a vendor says no, its adapter is removed | the design must not depend on a contested use | owner; runner | |

**A goal started with `hx`** (decision of 2026-12-25, a personal alpha) departs from three of these rules. The owner carries what follows from it.

- **Rule 5:** one owner, but several accounts per vendor, each with its own folder and sign-in, one of them perhaps the sign-in that the tool has on this Mac anyway ([13](13-account-pools-and-routing.md), section 9). No official text was found that allows or forbids one person two accounts of one vendor. Google forbids pooling entitlements "across multiple users"; here there is one. A vendor could still limit or suspend an account.
- **Rule 6** stays: a limit closes the account until its reset, and nothing is done to get round it. Other accounts of the owner go on with their own allowance.
- **Rules 7 and 9:** no limit on how many sessions run at once, no reserve and no lease. The swarm works until the owner stops it, starts something new, or something blocks. What keeps a person answerable is that only the owner starts a goal, sees at every moment what the keeper measures with, and can stop at any time. Nothing waits for an approval: the owner decided on 2026-12-26 that the keeper acts for them.

Rules 7, 9 and 10 are our reading of prudent use. No vendor has approved them, and none has said that they are enough.

## 3. What remains the owner's

Only the owner can answer these. The harness assumes the cautious answer until then.

| Question | Default until answered | Recorded with |
|---|---|---|
| [Q1](open-questions.md#q1): is round-the-clock use of these plans acceptable, given what the terms leave unsaid? | nothing runs unattended on a real plan | a decision in [decisions.md](../decisions.md); then `hx lease` each time |
| [Q2](open-questions.md#q2): are the plan tiers as assumed, is the Claude account verified, are the three training switches and paid overflow off? | no attestation, no `private` work; no overflow attestation, no leg | `hx attest` (D-01, D-02) |
| [Q3](open-questions.md#q3): is it acceptable that Google's family works on public trees only? | Google is `open` only | `hx attest`, if the owner clears it |
| [Q9](open-questions.md#q9): may a rented card of the same model be used, and with what spending limit? | no rented card | a decision, made in advance (D25) |
| [Q11](open-questions.md#q11): are the included API credits claimed, and is a private lane worth the extra surface? | zero credits, no API key | a decision |
| [Q12](open-questions.md#q12): is this design published before the current contest ends? | as Q12 states | a decision |

The owner also decides every release, every lowering of a class and every change to the protocol, the judge or a pack ([09](09-owner-controls.md), section 1).

## 4. If a vendor objects, restricts or changes its terms

| Event | What the harness does | What the owner does |
|---|---|---|
| a vendor states that this use is not allowed | nothing by itself | removes that adapter; the other families continue from files |
| an account is limited or suspended | class `AUTH` or `QUOTA`; the provider is disabled or closed; questions move | follows the vendor's appeal path if there is one; never opens a second account |
| a tool changes behaviour or version | the adapter is quarantined until `hx doctor` passes | looks, updates the pin |
| a plan's limits change | the weekly re-derivation of budgets shows it | adjusts the reserve if needed |
| the terms change | nothing by itself | reads them again. PROPOSED: the terms are read again at every change of a tool's pin, and the date is recorded with the pin |

All three vendors changed plans or limits this autumn. The design expects the next change.

## 5. The risk table

The risks and responses are those of the founding issue, section 16. The last two columns are this spec's.

| # | Risk | Response | Owned by | How we notice |
|---|---|---|---|---|
| 1 | A vendor restricts or suspends unattended use; the terms are silent or restrictive at two of three | small fleet, unmodified tools, lease, reserve, stop switch, any family replaceable. If a vendor says no, its adapter is removed. The residual risk is the owner's | runner, adapters; the owner | class `AUTH`; a notice from the vendor; the quota ledger |
| 2 | Limits and tool behaviour change | thin adapters, pinned versions, `hx doctor` at every start, budgets re-derived weekly | adapters, runner | `hx doctor`; the version check before every leg; a jump in quota per leg |
| 3 | The card is taken by other users | work on stored trials; hours lost are logged; D25 | bench, runner | a foreign process on the device; the alert of [09](09-owner-controls.md), section 6 |
| 4 | The private card misleads despite calibration | prediction against official result is tracked; the margin widens when they disagree; riders | bench (panel), release | the running table of prediction against result; M3-T01 |
| 5 | The harness itself is wrong | a null arm in every job, a daily stack race, planted slow builds; a change to the judge needs the owner and a replay of all past verdicts | bench | the freeze of D21; M0-T01 to M0-T04, M0-T10 |
| 6 | Agents exploit the metric (reported in 73.8 % of kernel optimisations on one benchmark, abstract only) | exactness on full output, clean builds, no access to the protocol, the forced-on check | bench; the zones | M0-T05, M0-T06; a candidate's reported path |
| 7 | Privacy through a vendor (no plain guarantee from Google; 30-day retention at Anthropic with training off; no retention period found for the ChatGPT plan) or through rivals' text read as instructions | classes, clearance, `sealed`; rivals' text is data, read in a leg without credentials | runner, release, watcher | M2-T03, M3-T03 |
| 8 | The founding issue shows rivals how we work | it carries method and rounded figures, no finding about the benchmark; the owner decides whether to post it before the current contest ends | the owner | [Q12](open-questions.md#q12) |
| 9 | We build the harness instead of competing | M0 is three days and useful alone. Stop there if it is enough | the owner | the budget of [M0](../milestones/M0.md) |

Risks the founding issue names outside its table:

| Risk | Response | Owned by | Where |
|---|---|---|---|
| Money is spent by accident: a set API key bills an API account; paid overflow continues at paid rates | refuse to start if money could be spent; the design assumes zero credits | adapter `preflight` | D30; [07](07-quota.md), section 10 |
| The worker zone is taken for a security boundary. It prevents accidents and no more | no credential in the worker zone; clean-tree builds; pinned artifacts | supervisor, bench | D2; [01](01-architecture.md), section 2 |
| In a goal started with `hx` the agents run under the owner's own user. The wall closes hx's records, the project and the other accounts' folders; the rest of the home folder and the network are open, so an agent can read a private file and send it | said in plain words where accounts are connected; no session starts when the wall fails its own check | adapters; the owner | [06](06-adapters.md), section 11.1 |
| The release rule rests on one release | both thresholds are starting values; prediction and result are logged for every release | release | D39; [Q8](open-questions.md#q8) |
| The fleet-size estimate rests on thin data | start with one leg; measure quota per leg from the first one | runner | section 4.1; [07](07-quota.md) |
| The swarm does not beat one restarting agent | experiment E2 decides; if it does not, the relay is the default | the owner | [experiments](../experiments.md) |
| A tool's sandbox differs from what was checked | the file drop needs neither sockets nor commits; `hx doctor` repeats the check through each tool | adapters | D3; D-04 |

## 6. Reuse and licences

- **Reused as they are:** the three official tools, git, SQLite and the OS service manager (founding issue, section 13).
- **Ideas, not code,** from the projects the evidence appendix lists in its section 8.
- **Not adopted:** mixed-family runners that take a vendor token from the keyring or parse terminal screens, and open agent tools that put a plan sign-in behind their own loop. They conflict with rules 2 and 4.
- **Check licences before copying code.** One session manager surveyed is AGPL, and two tools carry riders that grant no rights to named model vendors.

## 7. What is still open

| Point | Where |
|---|---|
| what "ordinary, individual usage" means for one person's round-the-clock use | not resolved by any source; [Q1](open-questions.md#q1) |
| how OpenAI's clause on programmatic extraction relates to `codex exec` on a plan | not resolved by any source |
| whether Google's telemetry setting, once off, means no training | not resolved by any source; [Q3](open-questions.md#q3) |
| the real plan tiers and switches | D-01, D-02 |
| the real concurrency each plan tolerates | D-14 |

## 8. Goals that act on a platform

Amended by D54 and D55 (any-goal judges). A goal in the world adds a fourth set of terms to those of the three vendors: the terms of the platform it acts on. This file quotes none of them, and section 1 does not cover them. **Nothing in this repository says that a platform's terms permit a given use.** The residual risk is the owner's, as in section 3.

| Rule | Enforced by |
|---|---|
| The platform's current terms are text in the pack (`RULES.md`), read by the owner | the pack's author; `hx attest`, subject `action_terms` |
| Without that attestation an action type runs in mode `manual` only: the owner publishes by hand | release, guard 1 of [08](08-privacy-and-release.md#143-the-guards-and-their-order); D-24 |
| The harness reads a platform only through an official interface, or through the owner's own export | watcher; the pack's `observe` |
| Bought or automated engagement, other accounts, impersonation and writing the metric are never carried out, whatever a charter says | the core's forbidden classes ([11](11-goals-and-judges.md#115-what-is-never-done)) |
| Generated content is labelled where the platform requires it | the pack's `act prepare`; the owner's reading of each payload |

Risks that the any-goal amendment adds to section 5:

| Risk | Response | Owned by | How we notice |
|---|---|---|---|
| A judge that legs built is wrong in a way nobody planted | outside anchors, the audit, the owner's promotion check; new versions are planned for | bench; the owner | the gap between working part and audit; a lost promotion check; a judge issue |
| A graded judge drifts when its model changes | grader versions in the lock; known pairs in every job; the fixed pairs scored again | bench, adapters | the freezes `model_changed` and `drift` |
| The owner tires: ratings stop, approvals become a reflex | the owner's minutes as a budget; batched approvals; the approval canary; no acceptance without ratings | release, bench | the alert `ratings_needed`; the canary's record |
| Optimising for an audience produces harm or deception | tripwires fixed before the work; forbidden classes; mode `manual` | bench, release | a tripped wire; the owner's reading of each payload |
| The platform acts against the owner's account | official interfaces only, attested terms, the charter's rate limits, no automated engagement | release; the owner | a refused action; a notice from the platform |
| An outcome in the world is not reached | none: the harness promises no outcome, and a goal may end as `ended` | the owner | `hx goal show` |

## 9. Strategic partner and interactive sessions

Amended by D59 to D64 (strategic partner and owner loop). Risks added by M6:

| Risk | Response | Owned by | How we notice |
|---|---|---|---|
| Strategic lock-in by the persistent strategist | ledger-anchored notebook, periodic session resets (`hx strategist reset`), and one reserved unsteered exploratory lane (D62) | runner; the owner | unsteered lane outperforming steered lanes in `hx feed` / E9 |
| Sycophantic excitement over unconfirmed numbers in `hx talk` | hard program-generated ledger header on every digest; mandatory record ID, origin and rung on every claim; origin wall (D64) | runner; ledger | uncited claims refused (`uncited_number`); digest header shows `unproven`/`frozen` |
| Strategist quota drift or runaway wake-ups | event-driven debounced wake-ups only; `budget.strategist_share` cap (default 0.05); lease and `STOP` guards (D60) | runner | alert `goal_budget_spent`; `hx strategist status` |
| Interactive owner chat leaking private data or contaminating workers | cleared provider only, web search & vendor feedback off (D64); strict one-way isolation of debrief transcripts (D63) | runner; the owner | M6-T07, M6-T09 canaries |
| Owner spends attention chatting instead of rating anchors or checking promotions | `hx talk` minutes logged alongside rating minutes in `hx status`; graded judges still freeze without ratings | bench; the owner | `hx status`; alert `ratings_needed` |
