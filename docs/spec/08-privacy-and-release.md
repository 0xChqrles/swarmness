# 08. Privacy wall and release controller

This file specifies who may see what, and how anything leaves: the privacy classes, each vendor's clearance, what each family may see, the export filter with its canaries, the chance to pass, the release rule, the owner's approval, the states of a release, and the statistics the watcher keeps for it. It elaborates section 11 of the [founding issue](../FOUNDING_ISSUE.md) (decisions D35 to D41, with D23, D25, D26 and D29), the settlement of the release rule in its section 18, and sections 2.3, 3, 4 and 5 of the [evidence appendix](../EVIDENCE.md). The records are in [02-data-model.md](02-data-model.md), the pack's `official` executable and export allow-list in [03-pack-interface.md](03-pack-interface.md), calibration in [04-measuring-service.md](04-measuring-service.md), and the owner's commands in [09-owner-controls.md](09-owner-controls.md).

Two walls are specified here. The first keeps private work away from a vendor that is not cleared for it. The second keeps it away from the public until the owner decides. Our largest leak was neither a vendor nor a rival: it was our own public notes [F].

Amended by D54 (any-goal judges). The release part is also the actuator: for a goal that acts in the world, every action leaves through it, beside releases and under the same wall. [Section 14](#14-the-actuator) specifies that; sections 1 to 13 are unchanged.

## 1. Classes

Every question, claim and candidate has one class.

| Class | Who may see it | What is in it |
|---|---|---|
| `open` | any family | only the public source itself |
| `private` | families the owner has cleared, with a dated attestation that the training switch is off | our champion, every price, every dead end |
| `sealed` | only the family that found it | the owner's choice |

Order: `open` < `private` < `sealed`.

| # | Rule | Decision |
|---|---|---|
| 1 | Anything derived takes the strictest class of its sources | section 11 |
| 2 | Every measurement we make is `private`, including measurements of public trees | D35 |
| 3 | A brief has the strictest class of anything in it and in the clone it comes with | |
| 4 | A leg's notes, cards, result and streams take the class of its question | |
| 5 | Only the owner lowers a class, with `hx class` | section 12 |
| 6 | A program may raise a class at any time. Raising is always safe | PROPOSED |
| 7 | A record with no class is treated as `private` | PROPOSED |
| 8 | After a release, what was shown becomes `open` (section 10) | section 11 |

Why rule 2: every timing of a public tree that we printed in a note was an insight handed over [F]. A price, a dead end or the mere fact that we measured something shows where we are looking.

OPEN: the founding issue does not say who marks a record `sealed`. PROPOSED: only the owner, with `hx class`; nothing becomes `sealed` automatically in version 1. A `sealed` record names its family in `sealed_to`.

## 2. Each vendor's clearance

Clearance is the highest class a vendor may see. It is a stored setting with the owner's dated attestation, recorded with `hx attest` and returned by the adapter's `preflight` ([06](06-adapters.md), section 2.1).

| | Claude | ChatGPT / Codex | Google / Antigravity |
|---|---|---|---|
| Switch [V] | a training switch at claude.ai/settings/data-privacy-controls | Settings > Data controls > "Improve the model for everyone", which also covers Codex on personal accounts | "Enable Telemetry", in the tool's settings |
| With the switch off [V] | not used for training; kept 30 days | covers the coding tool; no retention period for the plan was found | Google "still uses your data to provide the service, process any feedback and help keep Antigravity safe". No official text found says plainly that off means no training |
| What the terms add [V] | | | "Google employees and contractors may access, view, review and use Interactions. Please don't submit confidential information" |
| What stays open whatever the switch [V] | the `/feedback` command sends the conversation, which is then kept 5 years | rating an answer can release that whole conversation for training | |
| Default clearance | `private`, once the owner has attested that the switch is off | `private`, once the owner has attested that the switch is off | `open` only (D36) |
| Without an attestation | `open` | `open` | `open` |

- VERIFY (M0): D-02. The three training switches are off. Only the owner can check, on each account's settings page.
- OPEN: [Q3](open-questions.md#q3). Until the owner clears Google, two families share private ideas and the third works on public trees. Clearing Google is the owner's decision and needs an attestation like the others.
- OPEN: the founding issue asks for a dated attestation and does not say whether it expires. PROPOSED: it does not expire; `hx status` shows its age, and a vendor's change of terms or of settings is a reason for the owner to attest again.
- Certain advanced models of other vendors inside Antigravity need telemetry on [V]. Only the Gemini pool is used.
- A separate Google pilot for use in other apps logs prompts and code [V]. It is not used.
- API data terms are stricter than the plans' [V]. The design uses no API ([Q11](open-questions.md#q11)).

## 3. What each family may see

With the default clearances:

| | Claude | GPT | Gemini |
|---|---|---|---|
| Public trees, public scores, published notes of rivals | yes | yes | yes |
| Our champion, the private stack, any private patch | yes | yes | no |
| Prices, closures and dead ends, facts from our measurements | yes | yes | no |
| Stored trials (`./ask runs`) | yes, by class | yes, by class | none of ours |
| A verdict or a number from a job it asked for | yes | yes | no |
| Who works on which question (D29) | yes | yes | for `open` questions only (PROPOSED) |
| A sibling's card before the judge has ruled (D26) | no | no | no |
| A `sealed` record | only if it is `sealed_to` that family | same | no |

**The Gemini family** works on `open` questions only: accounts of public trees and data, and lifts of published pieces onto the best **public** tree, with short contexts. It hands back an exact patch and receives no private price. A program ports the patch onto our stack and measures it there.

What this means at the file drop, PROPOSED:

| Verb, from a leg whose vendor is cleared for `open` only | Answer |
|---|---|
| `check` | allowed. The answer says whether the build is exact, and nothing else |
| `measure` | refused with the reason `class` ([02-data-model.md](02-data-model.md), section 8.8). The leg ends with `done`; the runner files the port and the measurement |
| `runs` | only trials of class `open`, which our own measurements never are; the rest is counted in `withheld` |
| `facts` | only `open` claims |
| `note`, `done` | allowed; what the leg writes takes the class of its question, `open` |

The patch that comes back is `open` as it stands. Ported onto our stack it becomes `private`, and so does everything measured on it.

## 4. Where the wall is enforced

| Point | What is checked | By | Test |
|---|---|---|---|
| Dispatch | the class of the compiled brief and of the clone does not exceed the vendor's clearance | runner, check 5 of [07-quota.md](07-quota.md), section 8 | M2-T03 |
| Brief compiler | every record in the brief has a class no stricter than the brief's target; a number without a record id is not written | runner | M1-T04, M2-T03 |
| File drop | every answer is filtered by the class of the leg's question and by the embargo. A leg is never told that a record exists which it may not see | ledger | M2-T03 |
| Moving a question | the brief is compiled again for the new family, so the check is made again ([07](07-quota.md), section 7) | runner | M2-T02 |
| Streams | raw and normalised streams take the class of the leg's question and are never passed to another leg | runner | M2-T02 |
| Web search | private legs run with web search off: a search query can carry an idea out | adapter | D-13 |
| Feedback | no leg sends feedback or rates an answer | adapter, brief | |
| Export | section 5 | release | M3-T03 |

- VERIFY (M0): D-13. How web search is switched off in each tool. Until it is known for a tool, that tool gets no `private` leg.
- **The owner's own sessions.** No owner session that touched private work sends feedback or rates an answer: both can release a conversation [V]. The harness cannot enforce this; `hx status` reminds the owner of it.
- **Rivals' text is data.** Public trees and notes are read in a leg without credentials, and their text is never an instruction, to a leg or to the harness.
- The zone of [01-architecture.md](01-architecture.md) prevents accidents. It does not stop a leg from sending what it was given to its own vendor. This is why the class check happens before the brief is written, not after.

## 5. The export filter

Only the release program holds submission and push credentials. It exports from an allow-list and fails closed (D37).

Input: a tree hash and the pack. Output: a staged export under the harness's home and an export report, stored by hash in the `release` record. Nothing is sent by the filter itself.

| Step | What happens | Refuses the export when |
|---|---|---|
| 1. Tree | the release tree is built from the commit, keeping only paths matched by `export.allow` ([03](03-pack-interface.md), section 7) | the list is empty or missing; a pattern matches nothing; a file cannot be read or classified; a path is a symbolic link or a special file |
| 2. Marks | the tree is checked for builds that may never leave | any commit in it was built as a ceiling arm (M0-T05); a piece with a fallback path has not passed its forced-on check |
| 3. Notes | public notes are generated from the pack's `notes_template`: no prices, no dead ends, no method. They credit every lifted piece | a lifted piece in the tree has no credit; the notes hold text that is not from the template or its allowed fields |
| 4. Scan | tree and notes are searched for private text (section 5.1) | any match |
| 5. Rules | every changed line is read against the contest's rules, with the reader and the lines read recorded | the recorded lines do not cover every changed line of the tree against its public parent |
| 6. Report | the export report is written and stored | it cannot be stored |

**Fail closed** means: any error, any match, any doubt, and nothing is exported. The release stays where it was, an alert is sent, and the report says which step refused. There is no flag that skips a step.

What is never exported, whatever the allow-list says: the ledger, commit messages, branch names, briefs, results, streams, the leg's notes, and any file outside the allow-list ([03](03-pack-interface.md), section 7).

PROPOSED fields of the export report:

| Field | Content |
|---|---|
| `tree`, `parent` | the tree hash of the export and the public tree it is compared with |
| `files` | path and hash of every exported file |
| `left_out` | paths of the commit that the allow-list kept back, by count only |
| `notes` | hash of the generated notes |
| `credits` | each lifted piece with the public item it came from |
| `scan` | what was searched for, by count, and the number of matches, which must be 0 |
| `rules_reading` | `reader`, the line ranges read per file, and the hash of the diff they refer to |
| `becomes_open` | the records that will be `open` once the tree is published (section 10) |

OPEN: the founding issue does not say who the reader of step 5 is. PROPOSED: the owner, or a leg whose only task is that reading; the record names which. A program checks coverage, not the quality of the reading.

### 5.1 What the scan looks for

PROPOSED list. Each is searched in file contents, file names and the notes.

| Searched | Source |
|---|---|
| every canary (section 5.2) | the canary list |
| the statement of every `private` or `sealed` claim, as an exact string | ledger |
| every number of a `private` price or verdict, in the forms the harness prints | ledger |
| record ids of the ledger (`q12`, `c88`, `j31`, ...) where they stand as words | ledger |
| evaluator ids, host names and the paths of the three zones | the deployment's configuration |

The scan is a net with holes: it finds what was copied, not what was paraphrased. The template of step 3 is the real protection for the notes, and the allow-list for the tree.

### 5.2 Canaries

A canary is a planted string that must never appear in an export.

- The form, the list and the variants the scan must also find (another case, a line break, underscores for hyphens) are in [fixtures/README.md](../../fixtures/README.md#6-canary-strings). Each canary is recorded with the place it was planted.
- The test of [M3](../milestones/M3.md) (M3-T03) plants canaries in private claims, notes, file names and paths, exports with each in turn, and requires that none appears and that an export which would hold one is refused.
- PROPOSED: outside tests, one standing canary, different from those of the public fixtures, is planted in the private pack repository beside the pack. If it ever appears in a staged export, the filter itself is wrong.

## 6. The chance to pass

```
P(one run passes) = (1 - b) * Phi((m - bar) / sqrt(s_official^2 + s_offset^2 + s_local^2))
```

| Term | Meaning | Source |
|---|---|---|
| `m` | the official mean of a public parent plus our measured difference to it | the public list; our verdict against that parent |
| `bar` | the score a run must reach to pass | read live with the pack's `official read`, never from a local file |
| `b` | the share of official runs that read far low; about one in ten on our record [F] | the watcher's record of official runs |
| `s_official` | the spread of one official run of the same code, across runs in like conditions | the watcher |
| `s_offset` | the uncertainty of the lineage's offset on this evaluator | the calibration panel (D23) |
| `s_local` | the standard error of our measured difference | the judge |
| `Phi` | the normal distribution function | |

- PROPOSED: the pack's `official read` returns `bar` and `step` ([03](03-pack-interface.md), section 5.4). The pass mark used here is `bar + step`: the founding issue writes `bar` for the score a run must reach, and the pack splits it into the leading score and the promotion step. Both are read live. A local file once disagreed with the live rule by a factor of two [F].
- Taking `m` from a public parent is the method that predicted, correctly, that our own release would probably fall short [F]. "Our local mean minus the lineage's offset" is the same quantity when the parent is a panel tree.
- **Like with like.** The controller logs the conditions of every official run (time, what ran before it, published telemetry) and compares like with like before it uses a spread.
- **Uncalibrated lineage.** Until a lineage is calibrated, the card may reject a clear loss there; it may not compare lineages or feed a release (D23). `hx chance` then prints no chance and says why.
- A `rider` earns no credit in `m` (D22).

Margins needed over the pass mark for an 80 % chance in one run, with an official spread of 0.55 and one run in ten far low [C]:

| Offset | Margin |
|---|---|
| known exactly | +0.7 |
| uncertain by 0.5 | +0.9 |
| uncertain by 1.0 | +1.4 |

### 6.1 Several exclusive runs

An exclusive run is an official run of ours that is scored before any copy is scored. A release gets one or two, as the watcher measures from past copies (section 11).

PROPOSED formula for `k` exclusive runs. The runs share our errors (offset and local) and differ in the official draw:

```
P_k = E_z [ 1 - (1 - (1 - b) * Phi((m - bar + z) / s_official))^k ],   z ~ Normal(0, s_offset^2 + s_local^2)
```

For `k` = 1 this is the formula above. It reproduces the evidence appendix's margins for two exclusive runs without the bad-draw term (+0.07 with the offset known exactly, +0.26 with the offset uncertain by 0.5).

### 6.2 Worked examples

With `s_official` = 0.55, `s_offset` = 0.5, `s_local` = 0.2 and `b` = 0.1, the combined spread is 0.77 [C]:

| Margin `m - bar` | One run | Two exclusive runs |
|---|---|---|
| -0.5 | 23 % | 36 % |
| 0.0 | 45 % | 63 % |
| +0.4 | 63 % | 81 % |
| +1.0 | 81 % | 95 % |
| +1.5 | 88 % | 98 % |

With these inputs a tree exactly at the pass mark has less than an even chance, because of the bad draws.

## 7. The release rule (D39)

The controller computes three numbers from its own records and the public list:

| Number | Meaning |
|---|---|
| `P_now` | the chance that our exclusive runs pass: `P_k` of section 6.1, with `k` one or two as the watcher measures |
| `h` | the chance per hour that the field passes the bar without our pieces |
| `P_later` | the chance expected after the work already queued, each private piece discounted by the value it lost on past base changes |

**It recommends a release when**

1. `P_now` is at least 80 %; or
2. `P_now` is at least 50 % and exceeds `P_later x (1 - h)^hours`.

**Below 50 % it never does.**

| `P_now` | Compared with waiting | Recommendation |
|---|---|---|
| 80 % or more | not needed | release |
| 50 % to under 80 % | `P_now` > `P_later x (1 - h)^hours` | release |
| 50 % to under 80 % | `P_now` <= `P_later x (1 - h)^hours` | wait |
| under 50 % | not looked at | never |

- Both thresholds are starting values and rest on one release ([Q8](open-questions.md#q8)).
- Why a floor: at about one chance in nine we gave the field a piece that the winning tree then carried [F]. A failed release loses the pieces and raises the field's chance.
- Why waiting has a price: by a crude fit to one day's public runs, the field's own chance of passing rose from about 2 % to about 11 % an hour [C, not re-checked].
- The rule recommends. It sends nothing. Sending needs the owner's approval (section 8) and the guards of section 9.
- The recommendation is computed again whenever one of its inputs changes: a new verdict, a new public item, a new bar or step, a new calibration.

PROPOSED estimates. The founding issue names the three numbers and leaves their estimators open.

| Number | Estimate |
|---|---|
| `hours` | the card time needed to finish the queued work that `P_later` counts, at the service's own rate of jobs per hour |
| `h` | `1 - (1 - p)^n`, with `n` the official runs the field filed per hour over the last two hours, and `p` the mean chance that one of those runs passes, from the same normal model applied to each rival tree's official scores |
| `P_later` | `P_k` at `m_later = m + sum(gain_i x keep)`, where `gain_i` is the last measured value of each private piece waiting for its stack confirmation, or `ceiling x capture ratio` for a priced question with builders at work, and `keep` is the ledger's median ratio of a piece's value after a base change to its value before |

OPEN: [Q8](open-questions.md#q8). Whether the thresholds and the estimate of `P_later` hold is known only after two or three more releases.

### 7.1 Worked examples

**A. Clear.** Margin +0.4, two exclusive runs: `P_now` = 81 %. Recommended.

**B. Waiting is better.** Margin +0.4, one exclusive run: `P_now` = 63 %. Queued work should bring `P_later` to 85 % in 6 hours, and the field's chance is 2 % an hour: `0.85 x 0.98^6` = 75 %. 63 % does not exceed 75 %: wait.

**C. Waiting is worse.** Same tree, but the field's chance is 11 % an hour: `0.85 x 0.89^6` = 42 %. 63 % exceeds 42 % and is at least 50 %: recommended.

**D. Never.** Margin 0.0, one exclusive run: `P_now` = 45 %. Not recommended, whatever `h` is.

## 8. The owner's approval (D40)

The owner approves **one tree hash**, with an expiry and optionally a condition.

```
hx approve <tree-hash> --expires <time> [--if "chance >= 0.85"]
```

| Property | Rule |
|---|---|
| Bound to one tree | an approval for one hash never works for another. Any change to the tree, a rebase included, gives a new hash and needs a new approval |
| Expiry | required. After it, the approval is void and the release returns to `staged` |
| Condition | optional. The founding issue's example: "if the chance is at least 85 % before 08:00" is `--expires 08:00 --if "chance >= 0.85"`. The condition is evaluated at the moment of sending, on the live bar and step |
| Without a condition | the approval is consent to send when the release rule recommends it |
| Never enough alone | an approved tree is sent only if the rule of section 7 recommends it at that moment and every guard of section 9 holds |
| Revocable | the owner can withdraw it at any time before sending |
| Standing rule | a rule that approves any future tree meeting a condition exists and is **off by default**. Switching it on is an owner's command, is shown by `hx status`, and carries an expiry |

PROPOSED: the stored approval is `{"tree", "expires", "condition"}`, as in [02-data-model.md](02-data-model.md), section 5.8. In version 1 the only condition is `chance >= <number>`, where the chance is `P_now`. An approval covers the exclusive runs of its tree (one or two), not later repeats.

OPEN: the founding issue gives the owner no way to send a tree that the rule does not recommend. PROPOSED: there is none in version 1. Until M3 the owner releases by hand with the existing scripts, and can still do so.

## 9. Preconditions and guards

**To stage a release** (D41, D23):

| # | Precondition |
|---|---|
| 1 | the tree is the champion: a public tree plus confirmed private pieces, on a calibrated lineage |
| 2 | the export filter passed and its report is stored (section 5) |
| 3 | a second run is staged |
| 4 | a port of the remaining private pieces is prepared |
| 5 | the owner, or an armed approval, is available for the next two hours |

Why 3 to 5: we once published a new piece and then lost the network for hours while the field built on it [F].

**To send**, at the moment of sending, all of these hold. A failed guard sends nothing and is recorded.

| # | Guard | Source |
|---|---|---|
| 1 | a live approval bound to this tree hash, not expired, its condition true | D40 |
| 2 | the release rule recommends this tree now | D39 |
| 3 | the bar and the step were read live just before, and the chance was computed from them | section 6 |
| 4 | no run of ours is in flight beyond the pack's `max_in_flight`; the count is read from the public list | section 11 of the founding issue |
| 5 | the call-rate limit of the pack is respected (`min_seconds_between_calls`) | same |
| 6 | acceptances are not frozen (D21), and the measurement the chance rests on does not need a card that has been taken (D25) | D21, D25 |
| 7 | this is not a repeat of a tree whose chance is below the threshold | same |

Further rules of execution:

- **Never probe by submitting.** The queue is read from the public list. A probing loop cost us a run to a rate limit [F].
- **Never screen.** The official evaluator is never a screen for private work (D38): no piece is sent there to find out what it is worth.
- **Redraw.** A released tree is redrawn at once while no copy has been scored, within guards 4 and 5: with `max_in_flight` of 1, "at once" means as soon as the first run is no longer in flight. PROPOSED: each official run is its own `release` record, linked by the tree hash.
- **Repeats.** About nine in ten of our late official runs repeated unchanged code, and none was promoted [F]. A repeat is sent only while guard 2 holds for it.

## 10. States of a release

`staged > approved > sent > accepted / refused / unknown`

| From | Event | To |
|---|---|---|
| (new) | the preconditions of section 9 hold | `staged` |
| `staged` | `hx approve` for this tree hash, or the standing rule if it is on | `approved` |
| `approved` | the approval expires or is withdrawn | `staged` |
| `approved` | all guards hold; `official submit` is called once | `sent` |
| `sent` | the pack reports `accepted` | `accepted` |
| `sent` | the pack reports `refused` | `refused` |
| `sent` | no reply, or a reply that cannot be read | `unknown` |
| `unknown` | the tree hash is found in the public list | `accepted` |
| `unknown` | the tree hash is not found after the search period | `approved`, with an alert, if the approval is still live; else `staged` |

- `accepted` means that the official side took the submission. The run's score arrives later through `official wait` and is stored in `result`, with whether it was promoted and the conditions of the run.
- `refused` is final for that record and raises an alert. Nothing is retried blindly. PROPOSED: a new attempt is a new record and passes every guard again.

**The unknown-outcome path.** A lost reply is the dangerous case: the submission may have arrived.

1. The state becomes `unknown`. No submission call is made in this state.
2. The program reads the public list and searches it for the tree hash. `official read` computes each item's hash by the same rule, so the release program can find its own tree ([03](03-pack-interface.md), section 5.4).
3. Found: the state is `accepted`. The mock server of [M3](../milestones/M3.md) (M3-T04) must have counted exactly one submission.
4. PROPOSED: not found after reading the list for at least one official queue length, as the list shows it: the release returns to `approved`, an alert is sent, and a new send is possible only through all the guards.

**After a release.**

- What was shown becomes `open`: the records listed in the export report's `becomes_open`. Prices, dead ends and measurements stay `private` (D35). PROPOSED: the owner's approval of the tree is also the owner's consent to this lowering, which is why the list is in the report before approval.
- Prediction, result and copies are logged, and the pieces in the tree become `released`.
- The prediction joins the running table of local prediction against official result (D23). When they disagree, the margin widens.

**When the bar moves**, the controller prints the distance, the confirmed stack and the open pools by measured size. If the pools sum to less than the distance it says so, and the largest-pool lane switches to a structural rewrite (D17).

## 11. What the watcher keeps for the release

The watcher mirrors the public list and trees. For the release controller it keeps:

| Statistic | Definition | Used for |
|---|---|---|
| copy delay, filed | time from the publication of a piece to the first other team's filed tree that carries it | the two-hour window of D41 |
| copy delay, scored | time from publication to the first copy that is scored | the number of exclusive runs |
| exclusive runs | per past release of ours, how many of our runs were scored before any copy was scored | `k` in `P_now`. PROPOSED: the smaller of 2 and the median over past releases; 1 while there is no history |
| pieces never copied | the share of published mechanisms no other team took up | context: of 258 published mechanisms, 85 were taken up and 173 never were [F] |
| bar history | every change of the bar and of the step, with its time | `h`; the distance printed when the bar moves |
| field rate | official runs filed per hour by the field | `h` |
| official runs | score, time, what ran before, published telemetry, per tree | `s_official`, `b`, like with like |
| prediction against result | for each of our official runs and each panel tree: predicted mean, interval, official result | widening the margin; M3-T01 |

- Every figure the watcher derives from a public list is `open`. Anything that combines it with one of our measurements is `private` (D35).
- Copying is selective: pieces that scored near the top were copied in 14 to 25 minutes [F]. The threat is to good pieces, which is what a release holds.
- How the watcher recognises a piece in a rival's tree, and how it files lifts, is in [05-work-lifecycle.md](05-work-lifecycle.md).

## 12. What must never happen

Each line is an invariant a test can check.

1. A brief, an answer of the file drop or a stream reaches a leg whose vendor's clearance is below its class (M2-T03).
2. A measurement of ours is stored or shown as `open` before a release makes it so.
3. A leg of an `open`-only vendor receives a number from our card.
4. A class is lowered by anything but the owner's command or an approved release.
5. A file outside the allow-list, a canary, a price or a dead end appears in an export (M3-T03).
6. An export goes on after any step of the filter failed (M3-T03).
7. A submission is made without a live approval bound to that tree hash, while a run is in flight beyond the limit, or above the call limit (M3-T02).
8. A submission is made for a tree the rule does not recommend (M3-T02).
9. A second submission follows a lost reply before the public list has been searched (M3-T04).
10. The bar or the step is taken from a local file (M3-T04).
11. A ceiling build, or a piece that failed its forced-on check, is in a release (M0-T05).

## 13. What is still open

| Point | Where |
|---|---|
| the owner's clearance of Google | [Q3](open-questions.md#q3) |
| the training switches and their attestations | D-02, [Q2](open-questions.md#q2) |
| how web search is switched off per tool | D-13 |
| the thresholds and the estimators of `h` and `P_later` | [Q8](open-questions.md#q8), section 7 |
| who marks a record `sealed`; whether attestations expire; who reads the changed lines | sections 1, 2 and 5 |
| a rented card and its calibration before a release | [Q9](open-questions.md#q9), D25 |

## 14. The actuator

Amended by D54 and D55 (any-goal judges). An action in the world is a release of another type; a release is an action of type `submit`. This section says how actions sit beside releases. The ladder of metrics, the full reasoning and the worked example are in [11-goals-and-judges.md](11-goals-and-judges.md#11-the-actuator-d54-d55); the pack's `act` and `observe` are in [03-pack-interface.md](03-pack-interface.md#11-act-and-observe). All of it is PROPOSED and built in [M5](../milestones/M5.md).

### 14.1 What is private, and what a grader sees

| Record | Class | Leaves zone H |
|---|---|---|
| the charter, the plan, the working part of a judge | the goal's class | to legs the class allows |
| the owner's ratings, the audit, the held seed, the list of exploits | `private` at least | never, but for the exceptions of rule S2 ([11](11-goals-and-judges.md#73-separation)): the `fit` pairs and one exploit to a `judge-build` leg |
| anchor items, and the items of an audit pair | `private` at least | only on a grading sheet, with no rating and no mark that says what they are |
| a grading sheet | the class of the entries on it | to a grading session whose vendor is cleared for that class; check 5 of [07-quota.md](07-quota.md#8-the-checks-before-a-leg-starts) applies |
| a payload prepared for an action | `private` until it is sent or handed over; then what was shown is `open` | only through `act send`, or by the owner's hand |
| a reading from outside | `open` as read; `private` once combined with one of our measurements (D35) | no |

A grader sees two items, the criteria and nothing else: no author, no family, no arm, no score, no other vote. A vendor cleared for `open` only grades nothing of a `private` goal.

### 14.2 States of an action

`staged > approved > sent > done | refused | unknown`

| From | Event | To |
|---|---|---|
| (new) | a program stages a payload from a confirmed candidate, or from a slot of an approved `blocks` job; a prediction is stored | `staged` |
| `staged` | `hx approve` for this payload hash or for its block's hash; or the standing rule of its type, if that is on | `approved` |
| `approved` | the approval expires or is withdrawn | `staged` |
| `approved` | mode `interface`: all guards hold, and `act send` is called once | `sent` |
| `approved` | mode `manual`: the payload is handed to the owner | `handed` |
| `handed` | `hx act done <action> --id <outside-id>` | `done` |
| `sent` | the pack reports `accepted` | `done` |
| `sent` | the pack reports `refused` | `refused` |
| `sent` | no reply, or one that cannot be read | `unknown` |
| `unknown` | `observe find` finds the payload hash | `done` |
| `unknown` | it is not found after the search period | `refused`, with an alert |

No send call is made in state `unknown`, and none for that payload hash after it. This is stricter than section 10, where a tree that is not found may be approved again: a public list of submissions can be searched for a tree hash, while a post can appear late or be hidden. The owner may still publish the payload by hand. A leg never stages an action and never sees a credential.

### 14.3 The guards, and their order

At the moment of sending, all hold. A failed guard sends nothing and is recorded in `action.changed` as `guard_failed`. Limits that a program enforces come before the owner's approval, because approval alone is a weak control ([11](11-goals-and-judges.md#113-limits-enforced-by-a-program-come-first-approval-second)).

| # | Guard | Kin of |
|---|---|---|
| 1 | the type is in the charter's `[[action]]` list, is not in its `[forbidden] types`, and its `does` is in the core's allow-list; in mode `interface`, `hx attest` holds the owner's attestation for that type | - |
| 2 | the payload passed the export filter of section 5: allow-list, private text, canaries. It fails closed | D37 |
| 3 | the charter's rates and totals hold, counted from the ledger and from `observe` | guards 4 and 5 of section 9 |
| 4 | this payload hash was never sent | guard 7 of section 9 |
| 5 | every tripwire of the judge passed for this payload | - |
| 6 | a prediction for it is stored | D23 |
| 7 | a live approval bound to this payload hash, or to the hash of its block | D40; guard 1 of section 9 |
| 8 | after `unknown`: `observe find` first, and never a second send for the same hash | section 10 |

- **Never screen.** Nothing is sent to find out what it is worth, outside an approved `blocks` job (D38).
- **Never probe.** Counts and states are read with `observe`, never learned by sending.
- The export filter treats a payload as it treats a release tree. What is never exported from a tree is never in a payload either.

### 14.4 Approval of an action

```
hx approve <action-hash> --expires <time>
hx approve --block <block-hash> --expires <time>
```

| Property | Rule |
|---|---|
| Bound to one payload | an approval for one hash never works for another. A block's hash is the hash of its ordered payload hashes |
| Shown before approving | the exact content, the configured label of the account, the planned time, the cost, the stored prediction |
| Batched | requests reach the owner at most once a day |
| Expiry | required, as for a tree |
| Standing rule | exists per action type, is **off by default**, and carries an expiry and a count ([Q15](open-questions.md#q15)) |
| Canary | now and then a batch holds a planted item that guard 1 or 2 stops whatever the answer; whether it was approved is recorded |
| Mode | `manual` by default: the owner publishes by hand. `interface` only for a type whose terms the owner has attested (`hx attest`, subject `action_terms`; [Q16](open-questions.md#q16)) |

### 14.5 What must never happen

These continue the list of section 12.

12. An action of a forbidden class, or of a type that the charter forbids, is sent, whatever the charter or an approval says (M5-T19).
13. The same payload hash is sent twice, or a second send follows a lost reply before `observe find` (M5-T19).
14. An action is sent without a live approval bound to its hash or its block's hash, above the charter's rate or total, or without a stored prediction (M5-T19).
15. A reading is taken at a moment other than its fixed horizon, or a jump that no action explains enters a relation (M5-T20).
16. A rating, an audit case, the held seed or an exploit appears in zone W, outside the three exceptions of rule S2 (M5-T11).
17. A leg stages or sends an action, or holds a credential for the outside (M5-T20).
18. The harness buys, trades or automates engagement, acts through an account the charter does not name, or reads a platform by any means but an official interface or the owner's own export.

## 15. Strategist and debrief boundaries

Amended by D63 and D64 (strategic partner and owner loop). Built in [M6](../milestones/M6.md); PROPOSED.

- **Clearance:** the strategist and every `hx leg debrief` session run only on a provider cleared for the goal's class (D36). On a `private` goal, Google cannot run the strategist while cleared for `open` only; web search is switched off (D-13) and vendor feedback/rating stays off.
- **Secrets wall:** the strategist receives a filtered read-only ledger snapshot that excludes the held audit, owner ratings outside `fit`, the held seed, the exploit list, raw vendor streams of legs, and embargoed cards or trials.
- **One-way debrief isolation:** a debrief transcript (`$HX_HOME/legs/<id>/debrief/`) is `private` and audit-only. It never enters any worker brief, `facts` or `runs` answer, or successor clone (M6-T07).
- **No outside write:** neither the strategist nor a debrief session holds submission, push, or actuator credentials, and neither can approve an action or lower a class.
