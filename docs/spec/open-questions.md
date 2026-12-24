# Open questions

This file lists what is not decided and what is not known. It elaborates section 17 of the [founding issue](../FOUNDING_ISSUE.md) (the eleven open questions) and section 6 of the [evidence appendix](../EVIDENCE.md) (the items to verify in M0). Each entry says who can answer it, what it blocks, and what the harness does meanwhile.

When a question is answered, record the answer in [decisions.md](../decisions.md), correct the specs it touches, and mark it here as closed with the date. Do not delete it.

## 1. Summary

`Q1` is open question 1 of the issue; the numbers follow its section 17.

| | Question | Who answers | Blocks | Default meanwhile |
|---|---|---|---|---|
| [Q1](#q1) | Is round-the-clock use acceptable? | owner | M1-T05 and every unattended run | nothing unattended on a real plan; legs only under a live lease |
| [Q2](#q2) | Plan tiers, verified account, switches off? | owner | D-01, D-02, and so M1 | no attestation, no `private` work; no overflow attestation, no leg |
| [Q3](#q3) | Google on public trees only? | owner | the clearance table of M2 | Google is `open` only |
| [Q4](#q4) | Where does the supervisor run? | owner | the unattended parts of M1 | none given by the issue |
| [Q5](#q5) | OS user or virtual machine? | `hx doctor` (D-03) | the worker zone in M1 | a separate OS user |
| [Q6](#q6) | Codex: `exec` or the app-server for legs? | builder, after D-09 | a second Codex leg | `exec` for work, the app-server for quota |
| [Q7](#q7) | Is there a hidden error per job? | measurement (E0) | nothing; it sets the constants of the judge | plan with 0.25, take the error from the copy |
| [Q8](#q8) | Do the release thresholds hold? | two or three more releases | nothing | 80 % and 50 % |
| [Q9](#q9) | May a rented card be used? | owner | the pre-approved card of D25 | no rented card |
| [Q10](#q10) | Start from the champion or a runner-up? | no source settles it | nothing | the champion |
| [Q11](#q11) | API credits claimed, private lane? | owner | nothing | zero credits, no API key |
| [Q12](#q12) | Publish this design before the current contest ends? | owner | making this repository public | keep the repository private |

## 2. The questions

### Q1

**Is round-the-clock use of these plans acceptable to the owner, given what the terms leave unsaid?**

- **Who can answer:** the owner. No official definition of "ordinary" use was found.
- **Blocks:** the real night of [M1](../milestones/M1.md) (M1-T05) and every unattended run after it.
- **Default meanwhile:** nothing runs unattended on a real plan. The small fleet, reserve, lease and stop switch reduce the uncertainty; they do not remove it.
- **Read:** [10-risks-and-terms.md](10-risks-and-terms.md)

### Q2

**Are the plan tiers as assumed, is the Claude account verified, are the three training switches and paid overflow off?**

- **Who can answer:** only the owner, on each account's settings page, recorded with `hx attest`.
- **Blocks:** D-01 and D-02, and so M1.
- **Default meanwhile:** a vendor without a dated attestation gets no `private` work, and no leg starts without the overflow attestation (D30).
- **Read:** [06-adapters.md](06-adapters.md), [07-quota.md](07-quota.md)

### Q3

**Until the owner clears Google, two families share private ideas and the third works on public trees. Is that acceptable, given the wish that all three share ideas?**

- **Who can answer:** the owner.
- **Blocks:** the clearance table of [M2](../milestones/M2.md), and which questions Gemini can take in E1 and E4.
- **Default meanwhile:** Google is `open` only (D36). It hands back an exact patch and receives no private price; a program ports the patch and measures it.
- **Read:** [08-privacy-and-release.md](08-privacy-and-release.md)

### Q4

**Where does the supervisor run: an always-on machine or the owner's laptop?** The host must stay awake.

- **Who can answer:** the owner.
- **Blocks:** which OS service manager and worker user M1 sets up, and M1-T05. M0 does not need the answer.
- **Default meanwhile:** the issue gives none. PROPOSED: develop on the machine where the tools are already signed in, and keep the service definition in one file so that it can move.
- **Read:** [01-architecture.md](01-architecture.md)

### Q5

**Is a separate OS user enough for the worker zone, or do we need a virtual machine?** A Linux container cannot use sign-ins stored in the macOS Keychain.

- **Who can answer:** `hx doctor`, item D-03.
- **Blocks:** the worker zone of M1.
- **Default meanwhile:** a separate OS user; a Linux virtual machine if the three sign-ins do not work there (D2).
- **Read:** [01-architecture.md](01-architecture.md)

### Q6

**Codex: is `exec` for work plus the app-server for quota enough, or do we move to one app-server holding all threads when a second Codex leg is wanted?**

- **Who can answer:** the builder, with the result of D-09.
- **Blocks:** a second Codex leg. The first one does not wait for it.
- **Default meanwhile:** `exec` for legs and the app-server for quota, with one Codex session.
- **Read:** [06-adapters.md](06-adapters.md)

### Q7

**Is there a hidden error per job, and where does it come from?**

- **Who can answer:** experiment E0: M0-T01, M0-T02, then the copy in every job.
- **Blocks:** nothing. The answer sets the judge's planning constants.
- **Default meanwhile:** plan with a per-job error of 0.25, show 0.36 as the pessimistic case, and take the error bar from the running history of copy-minus-base (D21). Verdicts print `spread provisional` until 20 null jobs exist.
- **Read:** [04-measuring-service.md](04-measuring-service.md), [experiments.md](../experiments.md)

### Q8

**Do the 80 % and 50 % thresholds, and the estimate of `P_later`, hold after two or three more releases?**

- **Who can answer:** the logged prediction, result and copies of later releases.
- **Blocks:** nothing.
- **Default meanwhile:** both thresholds as starting values (D39). They rest on one release.
- **Read:** [08-privacy-and-release.md](08-privacy-and-release.md)

### Q9

**May a rented card of the same model be used, and with what spending limit?**

- **Who can answer:** the owner, in advance.
- **Blocks:** the pre-approved card of D25, which the panel must calibrate before it is needed.
- **Default meanwhile:** no rented card and no spending. When the main card is taken, the service alerts, freezes releases that need a new measurement, and moves legs to stored trials.
- **Read:** [04-measuring-service.md](04-measuring-service.md)

### Q10

**Do new legs start from the champion or from a runner-up?** The sources disagree.

- **Who can answer:** nobody yet. No experiment of [E0 to E6](../experiments.md) tests it.
- **Blocks:** nothing.
- **Default meanwhile:** the champion, with the largest-pool lane free to start elsewhere (D17).
- **Read:** [05-work-lifecycle.md](05-work-lifecycle.md)

### Q11

**Are the included API credits claimed, and is a private lane worth the extra surface?**

- **Who can answer:** the owner.
- **Blocks:** nothing. A private lane on API credits is on the "not built until shown to pay" list.
- **Default meanwhile:** the design assumes zero credits and no API key anywhere (D30).
- **Read:** [07-quota.md](07-quota.md), [EVIDENCE.md](../EVIDENCE.md) section 4.4

### Q12

**May this design be public before the current contest ends?** PROPOSED number: the issue raises this in its risk table (section 16) and in EVIDENCE.md, section 12, not in its list of open questions.

- **Who can answer:** the owner.
- **Blocks:** making this repository public. Nothing in M0 to M4 needs it to be.
- **Default meanwhile:** PROPOSED: keep the repository private until the owner has decided. A repository can be opened later; it cannot be made unread.
- **Read:** [10-risks-and-terms.md](10-risks-and-terms.md)

## 3. To verify in M0

`hx doctor` records a yes or no for each item. The first fourteen are EVIDENCE.md, section 6, in its order; what each answer changes is in [M0](../milestones/M0.md#hx-doctor). None of these has been run: the facts come from documentation and help output. Items marked (owner) need the account owner.

| Doctor item | VERIFY (M0): | Tools | Bears on | Assumed until checked |
|---|---|---|---|---|
| D-01 | the three plan tiers; whether the Claude account is verified (owner) | all | Q2 | the tiers of the founding issue, section 4.1 |
| D-02 | the three training switches and paid overflow are off; whether the API credits were claimed (owner) | all | Q2, Q11, D30, D36 | not off, and not claimed |
| D-03 | each sign-in works, and stays valid, under the worker OS user | each | Q5, D2 | nothing; the fallback is a virtual machine |
| D-04 | the file drop works inside each tool's sandbox; whether sockets and commits are blocked, through `codex exec` and `agy` | each | D3 | sockets and commits blocked, file writes allowed, as our check of one sandbox showed |
| D-05 | which permission settings let a leg build and test in its clone without prompts | each | D30 | the flags in EVIDENCE.md, section 4 |
| D-06 | whether `rate_limit_event` appears in the `claude -p` stream; whether the status-line limits or `claude -p "/usage"` can be read headless | `claude` | D32 | only the `system/api_retry` events |
| D-07 | whether a Claude run that fails at the watchdog's cap still carries the structured reset time | `claude` | D33 | it may not; a limit without a reset time has its own row in the failure table |
| D-08 | whether `codex exec --json` carries rate-limit fields in the installed version; the exit codes of `codex` and `agy` at a plan limit | `codex`, `agy` | D31, D32 | no such fields; exit codes prove nothing |
| D-09 | whether one `codex app-server` can hold several threads with separate working directories and sandboxes | `codex` | Q6 | not relied on |
| D-10 | the shape of `agy usage --json` on the paid plan | `agy` | D32 | one shape observed on a free account, version 1.5.20 [R] |
| D-11 | whether two concurrent `agy` processes stay apart, with and without `--no-server` | `agy` | D27 | they do not: one session |
| D-12 | the setting that caps subagents | `codex`, `agy` | D34 | unknown; subagents count as sessions |
| D-13 | how web search is switched off | each | D36 | unknown; private legs need it off |
| D-14 | the real concurrency ceiling: raise by one a day while the throttle rate stays near zero | each | D27 | start at one; ceilings of 4 (Claude), 2 (Codex) and 2 (Antigravity, only after D-11) |

Section 14 of the founding issue names four more checks, which [M0](../milestones/M0.md#hx-doctor) numbers:

| Doctor item | Check | Tools | Bears on |
|---|---|---|---|
| D-15 | a schema-valid result comes back | each | D31 |
| D-16 | a used fraction and a future reset time are read for every window | each | D32 |
| D-17 | a denied tool call is detected | each | D31 |
| D-18 | no API-key variable is present in the environment a leg would get | each | D30 |

D-14 needs days of real legs, so it cannot be settled within M0's three days. M0.md proposes that it stays `unknown` until M2 and does not block M1.

## 4. Points the specs leave to the builder

`PROPOSED:` marks a detail a spec's writer chose; the builder may change it and writes the change back. `OPEN:` marks a point with no answer yet. To list both, from the root of the repository:

```sh
grep -rnE 'PROPOSED|OPEN:|VERIFY \(M0\)' docs packs fixtures AGENTS.md
```

One is needed before the first line of code: OPEN: the implementation language, chosen once in M0 and recorded in [decisions.md](../decisions.md).
