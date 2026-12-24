# Evidence appendix to the founding issue

This file holds what the founding issue cites and a builder looks up: field figures, statistics, the per-provider reference, the failure table, the list of things to verify in M0, the literature by question, the tools surveyed, the full reference list, the contested points, the interfaces in detail, and a record of the fact check.

## 1. Labels and limits

- **[M]** measured by the cited source. **[V]** vendor documentation or terms. **[R]** a user report. **[F]** our field notes. **[C]** our calculation or simulation. **[O]** opinion, or our own choice.
- Research was done on 2026-12-24. Vendor pages are mostly undated; "read" means the version of that day. Several were read through a summarising fetch, so quotations may not be exact to the letter.
- Papers were read in their relevant sections, not cover to cover, unless marked "abstract only". Most 2026 papers are preprints.
- No tool in section 8 was installed or run. No command in section 4 was run, apart from `--version` and `--help` and one sandbox check noted there.
- Field notes cover three days on one ranked GPU benchmark, by one team. Figures are rounded. Categories were assigned afterwards by hand, and most were not re-checked at the source.

## 2. Field notes in numbers

One *unit* is one point of the benchmark's score. A *job* is about seven minutes on the card and holds four interleaved rounds.

### 2.1 The instrument

| Quantity | Value | Note |
|---|---|---|
| Typical real gain of one piece | 0.3 to 0.75 units; one at about 1.1 | 0.3 is about 0.02 % of the score |
| One full-length run, standard deviation | 0.31 | half-length runs: 0.90, a false economy |
| Difference within one interleaved round | 0.43 | what two independent runs of 0.31 give: interleaving removes drift, not run-to-run noise |
| Same binary against identical copies, 14 runs a side | -0.03 (standard error 0.13) | no systematic offset |
| Seven byte-identical copies, one job each | 0.23 | the best direct measure of the per-job error |
| Single copies in ordinary jobs | +0.28 and -0.42, all four rounds agreeing | the source of our notes' reading of a hidden per-job error of about 0.3; the second was later explained as a two-sigma event among 15 candidates |
| Errors our tools printed | 0.04 to 0.20 | too small |
| Six arms in one job | error about three times larger | hence three arms |
| Same binary started about two seconds later | about +1.8 | caught by an equally delayed control |
| One official run of the same code | spread 0.5 to 0.9; about one run in ten 4 to 5 units low | an older estimate across mixed conditions: 1.7 |
| Resolving +0.7 on the official machine | 8 runs against 8 | about 100 minutes |
| Our card against the official machine | one code lineage read 2 to 3.5 units high locally; about 4 units of local gains from four rounds read about zero officially | by one reader's count the error ran two days and five official submissions |
| Five additions that tied locally | 0.8 to 1.5 lower officially | single official runs, compared with a tree picked for reading high: part of the drop is luck |
| Promotion step | about 6.5 units | the live rule; a local configuration file said twice that |

### 2.2 Where discoveries came from

| Origin | Pieces | Sum of first readings | Note |
|---|---|---|---|
| Accounting: what must happen against what does | 9 | about 9.3 | 4.0 of it one piece; 2.4 read on a different GPU model. The lead costs no card time |
| Combination, reopened closures included | 4 | about 12.8 | about 8 of it one piece, our only promotion after launch |
| Logs and traces that contradict an assumption | 7 | about 8 | |
| Measured ceiling, then builders | 5 | about 7.5 | 3.0 of it did not transfer to the official machine |
| Audit of generated code at one specific spot | 2 | about 2.9 | as a blind sweep of several hundred variants: nothing |
| Parameter search or free ideation | 1 | about 1.1 | lost on the next base; two readers disagree on its origin |
| Other | 2 | about 0.7 | |

The sums rank categories and predict nothing: gains on different bases and instruments do not add. We lack the hours spent on failures in each category. On the first day, on immature code with effects of 2 to 16 %, parameter search paid well.

Other counts:

- Free ideation: five events, no gain. One night: about 39 card jobs by our count, nothing kept. No token figure exists in the record.
- One family of settings was re-tested about 14 times. Four lanes had their answer after 11 to 30 minutes and ran 1.5 to 3 hours.
- Several builders on one priced question found a piece three times (nine, eight and four builders). One builder per unrelated idea found none.
- Lifting a published piece: 11 to 14 minutes to a first timed job, 28 to 40 minutes and 2 to 3 jobs to settle it; one took 5 jobs. Of 15 rival claims re-measured: 2 held at full size, 6 held smaller (their figure was 1.7 to 3.5 times ours), 5 did not hold, 2 reversed.
- Pieces do not add: parts summing to 1.15 read 0.73 together; one piece read +1.3 alone and +0.02 inside a stack.
- Base churn: four changes of base in about 22 hours. One piece read 1.3, then 0.5, then 0.33 on successive bases. Another read about +0.4 in a stack on one base and nothing on the next.
- The card: single jobs waited over an hour, twice; other users held it for about an hour, then for a whole evening. At least 5 jobs were lost to tooling.
- A rough yield: about 61 card jobs in the last two working windows for one private piece of +0.5, about 0.07 units per card-hour at eight jobs an hour (job counts are one reader's count).

### 2.3 Copying and release

| Quantity | Value |
|---|---|
| Pieces that scored near the top (ours) | copied in 14 to 25 minutes |
| All published mechanisms in the public history (258) | 85 taken up by another team: minimum 3.5 minutes, median 47, 27 within 30 minutes, 57 within 60. 173 never taken up |
| Our last release | about one chance in nine per run; first copy filed about 25 minutes later; three teams within about 25 minutes, six within about an hour and a half (our counts at 45 minutes disagree: five or six); a rival's tree carrying the piece filed about an hour and a half after ours and promoted under two hours after it |
| Exclusive runs | two of ours were scored before any copy was scored |
| Official runs filed | about 15 an hour by the field, 1.4 to 3 by us |
| Our late official runs | about nine in ten repeated unchanged code; none was promoted |
| The field's chance of passing the bar, crude fit on one day | about 2 % an hour at midday, about 11 % in the two hours before our release, far higher after it |

The last row is a calculation of ours [C], not a field record: a normal fit over a few dozen public runs of one day. It was not re-checked.

## 3. Statistics

All figures here are calculations or simulations of ours, with normal noise. The measuring service replaces them with its own from M0.

**Cost of a decision, counted in independent rounds (spread 0.43 per round).** A gain of 0.3 needs about 13 rounds for an 80 % chance of detection at 5 % false alarms; 0.6 needs about 3; 1.2 needs 1.

**Why the job is the unit.** Rounds inside one job may share an error. A rule with looks after 4, 8 and 13 rounds, under a per-job error of 0.3, accepts about 20 % of worthless candidates, 12 % of them at the first look, which is a single job.

**The verdict rule** (looks after 2, 4 and 8 jobs; accept at 2.0 standard errors; stop at or below zero), 400,000 simulated candidates:

| True gain | Per-job error 0.25: accepted, mean jobs | Per-job error 0.36: accepted, mean jobs |
|---|---|---|
| 0 | 5 %, 4.3 | 5 %, 4.3 |
| 0.3 | 90 %, 4.2 | 66 %, 5.1 |
| 0.6 | over 99 %, 2.2 | 99 %, 3.0 |

- Three independent simulations with a per-job error near 0.3 put the detection of a 0.3 gain at 66 %, 73 % and 79 %, depending on assumptions. Treat the table as an order of size.
- If the service assumes 0.25 and the truth is 0.36, false accepts rise from 5 % to about 15 %.
- A real 0.3 gain is stopped at an early look in about 5 % of cases at 0.25 and 13 % at 0.36. This is why `stopped` closes nothing.
- Voiding every job whose copy differs from the base by more than one standard error would discard 32 % of honest jobs, and 56 % with a per-job error of 0.3.
- Twenty null jobs leave the spread itself uncertain by about 16 % (one standard error), ten by about 24 %, seven by about 29 %.
- The service takes the standard deviation of copy-minus-base, one value per job, as the standard error of one job's candidate-minus-control. That is slightly conservative, because the control pools two arms.
- Looking after every run is unsafe: 11.4 % false accepts in one replay [Accept rules] [M].

**Selection.** After four rounds each, the best of 15 worthless candidates shows about +0.37 by luck. With 30 worthless candidates and 1 % independent noise per comparison, the best looks about 2 % faster.

**Bundles.** Four real gains of 0.3 are 1.2 units together and confirm at the first look. Outside evidence: eleven changes that could not be confirmed singly beat the baseline as a bundle on all four fresh seeds (https://alphasignal.ai/deep_dive/when-should-your-autoresearch-agent-trust-a-training-run, the free part of the article only).

**Chance that one official run passes.** `P = (1 - b) * Phi((m - bar) / sqrt(s_official^2 + s_offset^2 + s_local^2))`, with `b` the share of runs that read far low.

| Margin over the bar for an 80 % chance, official spread 0.55 | One run, `b` = 0.1 | One run, `b` = 0 | Two exclusive runs, `b` = 0 |
|---|---|---|---|
| offset known exactly | +0.7 | +0.46 | +0.07 |
| offset uncertain by 0.5 | +0.9 | +0.62 | +0.26 |
| offset uncertain by 1.0 | +1.4 | | |

Without the bad-draw term and with a perfect offset, a spread of 0.5 needs +0.4, +0.6 and +0.8 for an 80, 90 and 95 % chance; a spread of 1.7 needs +1.4, +2.2 and +2.8.

**Fleet size.** Dividing the measured size of the Claude plan (about $2,000 a week at API prices) by the measured cost of one relay worker in a public dataset [Swarm Scaling Laws data]:

| Evidence | Cost of one worker-hour | Workers the Claude plan can feed day and night |
|---|---|---|
| 1 relay ($525, 79 h) | $6.6 | 1.8 |
| 4 relays ($435, 37 h) | $2.9 | 4.1 |
| 8 to 32 relays | $4.6 to $5.2 | 2.3 to 2.6 |

Claude: roughly 1.5 to 4. Codex: 0.3 to 2 at the same hourly cost, weak. Google: no usable figure. The whole fleet: about 3 to 6 always-on workers. Token volume was measured on another workload, so this is an order of size. Logging the percentage of weekly quota per finished leg replaces the table within a week.

**The control experiment's pass mark.** If each block were a coin toss, "win both of two blocks" would pass 25 % of the time and "win three of four" 31 %. "Win at least two of three and lose none" passes at most 12.5 %.

## 4. The three subscriptions: reference per provider

The mapping of the tiers as bought ("20x", "5x", "20x") to today's plan names is the research's assumption, to confirm with the owner. Versions on the development machine at the time of writing: `claude` 2.1.358, `codex` 0.177.4, `agy` 1.6.3. Interactive shell aliases do not reach a binary spawned by a program, so the harness passes every flag explicitly.

### 4.1 Claude: Ultra (formerly "Max 20x"), Claude Code

| Topic | What the documentation says [V] |
|---|---|
| Plan | "10 times the Pro plan's usage every week". Verified accounts have no five-hour limit; unverified ones have a temporary one (no "Current session" bar in the usage settings means verified). One pool for the web, desktop and coding tools. Fable models: up to 50 % of the weekly limit, drawn from the same pool and used up faster. No token figure is published |
| Start | `claude -p "<prompt>" --output-format text\|json\|stream-json`; `stream-json` needs `--verbose` |
| Result schema | `--output-format json --json-schema '<schema>'`; the value is in `structured_output` and can be absent |
| Continue | `--resume <id>`, `--session-id <uuid>`, `--fork-session`, or `--input-format stream-json` on stdin |
| Permissions | `--permission-mode auto --permission-prompts none` denies anything that would prompt and lists it in `permission_denials` |
| Sign-in without a browser | `claude setup-token` makes a one-year token for `CLAUDE_CODE_OAUTH_TOKEN`, documented for scripts and CI |
| Never | `--bare`: it reads only an API key, never the plan sign-in, and is announced as the future default for `-p`. A set `ANTHROPIC_API_KEY` is used instead of the plan |
| Plan limit, text | `You've hit your session limit · resets 3:45pm`, `You've hit your weekly limit · resets Mon 12:00am`, plus Opus and Sonnet variants |
| Throttle, not quota | `Server is temporarily limiting requests (not your usage limit)`; retried by the tool |
| Plan limit, structured | in `stream-json`: `system/api_retry` with `error: "rate_limit"` and, with `CLAUDE_CODE_RETRY_WATCHDOG=1` on 2.1.348 or later, `usage_limit.resets_at` (Unix seconds) and `rate_limit_type`. In SDK messages: `rate_limit_event` with `rate_limit_info.status`, `resetsAt`, `utilization` |
| Waiting | `CLAUDE_CODE_RETRY_WATCHDOG=1` keeps an unattended run waiting through a limit; `CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS` makes it fail at once when the reset is further away than the cap |
| Quota between sessions | status-line JSON `rate_limits.five_hour` and `rate_limits.seven_day` (`used_percentage`, `resets_at`), after the first API response |
| Result traps | exit code 0 on success; on a rate limit `is_error` is `true` while `subtype` still says `"success"`; SIGTERM gives exit code 143 and records no result |
| Fan-out | 64 running subagents per session by default, set by `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`. "running ten agents in parallel uses quota roughly ten times as fast as running one" |
| Until 2027-01-03 16:00 PT | usage counts half: do not calibrate budgets on this period |
| Paid overflow | with usage credits on, work continues at API rates instead of stopping: keep it off |

- **Size [M, weak].** About $2,045 a week at API prices (13 accounts, one week; the source resells access) and $1,740 to $2,200 (one heavy user, rescaled). Planning figure: about $2,000 a week. From one second-hand pair of figures, Fable burns the week about 2.4 times faster per API dollar.
- **Concurrency [R].** No account-level cap found. In one user's log, minutes with a 429 were 0.4 % at 1 to 4 active sessions, 2.2 % at 5 and 14.3 % at 6 or more; the effect varied by day. Start at 1, ceiling 4.
- **Privacy [V].** A training switch at claude.ai/settings/data-privacy-controls. Off: not used for training, kept 30 days. The `/feedback` command sends the conversation, which is then kept 5 years.
- **Terms [V].** Consumer terms prohibit access "through automated or non-human means, whether through a bot, script, or otherwise", "except when you are accessing our Services via an Anthropic API Key or where we otherwise explicitly permit it", and sharing account credentials. The Claude Code legal page: "Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, individual usage of Claude Code and the Agent SDK"; Anthropic "reserves the right to take measures to enforce these restrictions and may do so without prior notice"; third-party developers may not "route requests through Free, Pro, Max, or Ultra plan credentials on behalf of their users". The same page does not restrict "an end user from signing in to the unmodified Claude Code binary with their own Claude subscription". The usage policy bars creating multiple accounts to circumvent guardrails. No text found defines "ordinary" or addresses round-the-clock or multi-session use by one person.

### 4.2 ChatGPT: Pro 100 (the "5x" tier), Codex

| Topic | What the documentation says [V], unless marked |
|---|---|
| Plan | "Pro plans currently have no five-hour limit." A weekly limit only, shared between ChatGPT and Codex. No multiple is published |
| Start | `codex exec --json "<prompt>"`. Events: `thread.started`, `turn.started`, `turn.completed` (with token usage), `turn.failed`, `item.*`, `error`. `-o <file>` saves the last message; `--output-schema <file>` enforces a schema |
| Continue | `codex exec resume <SESSION_ID>` |
| Permissions | the default sandbox is read-only; use `--sandbox workspace-write` (`--full-auto` is no longer supported). Project configuration loads only in trusted projects (`--trust`) |
| Long-lived control | `codex app-server`, a JSON-RPC protocol with threads, turns, approvals and rate limits. The local help labels it experimental |
| Quota | on the app-server: `account/rateLimits/read` returns `usedPercent`, `windowDurationMins`, `resetsAt` (Unix seconds), `rateLimitReachedType`; `account/rateLimits/updated` is pushed; a failed turn carries `codexErrorInfo: "usageLimitExceeded"` |
| Quota in `exec` | reported to carry no rate-limit fields, on version 0.169.1 [R]; not re-checked on 0.177.4 |
| Two texts to tell apart | `You've hit your usage limit ... try again at ...` is plan quota. `exceeded retry limit, last status: 429 Too Many Requests` is a throttle with quota intact: back off for minutes and do not resend, since interrupting and resending earned a new delay [R] |
| Sign-in | `codex exec` "reuses saved CLI authentication by default". "Use one `auth.json` per runner or per serialized workflow stream. Do not share the same file across concurrent jobs or multiple machines", because token refresh rotates |
| Fan-out | subagents are on by default, with a configurable thread cap |
| Cloud | shares the allowance and "may use more": not used |
| Paid overflow | existing credits can be used automatically at the limit: keep it off |

- **Size [M, weak].** A median of $175 a week at API prices (one user, before a doubling of the allowance) and about $988 (11 accounts; the source resells access). They differ by 5.6x; the doubling explains a factor of two. Treat the budget as unknown between about $350 and $1,000 a week until measured.
- **Concurrency [R].** No documented limit. Reports on Pro plans with quota left: more than about 2 to 3 simultaneous streams fail across all sessions; 4 to 5 child agents trigger account-wide 429s; on this tier, 7 threads gave 63 warnings in under an hour with waits of 63 to 578 seconds; four sessions that used to work began to fail. Start at 1, ceiling 2, subagents included.
- **Sandbox check, ours, twice (sockets and commits in a plain clone repeated by the fact check).** With `codex sandbox` in `workspace-write` on macOS (0.177.4, no model call), Unix sockets and localhost connections returned "Operation not permitted", `git add` and `git commit` failed in a linked worktree and in a plain clone, and writing a file into the workspace worked.
- **Privacy [V].** Settings > Data controls > "Improve the model for everyone" also covers Codex on personal accounts. Rating an answer can release that whole conversation for training. No retention period for the plan was found.
- **Terms [V].** The terms of use prohibit to "automatically or programmatically extract data or Output", to "circumvent any rate limits or restrictions or bypass any protective measures", and sharing account credentials. Documentation: "The right way to authenticate automation is with an API key. Use this guide only if you specifically need to run the workflow as your Codex account." The non-interactive page names "users who need ChatGPT/Codex rate limits instead of API key usage" as a case for account sign-in on trusted private runners, and the plan matrix lists "Codex SDK, `codex exec`, and scriptable workflows". The terms do not reconcile the first clause with that feature. Nothing found on unattended or multi-session use.

### 4.3 Google: AI Ultra ("20x"), Antigravity CLI

Gemini CLI stopped serving these plans on 2026-06-18. The subscription tool is `agy`.

| Topic | What the documentation says [V], unless marked |
|---|---|
| Plan | the Gemini quota refreshes every five hours until a weekly limit is reached; no sizes are published. Gemini models share one pool; other vendors' models sit on a separate fixed limit |
| Start | `agy -p "<prompt>" --output-format text\|json\|stream-json`, with `--json-schema`, `--model <slug>`, `--effort`, `--print-timeout 15m`. Response on stdout, diagnostics on stderr |
| Long session | `--input-format stream-json --output-format stream-json`, one JSON message per line; resume with `--conversation <id>`. `agy acp` serves the Agent Client Protocol over stdio |
| Status | one of `SUCCESS`, `ERROR`, `CANCELED`, `INTERRUPTED`, `INVALID`, `WAITING`, `RUNNING` |
| Permissions | allow tools in `~/.gemini/antigravity-cli/settings.json`, or pass `--dangerously-skip-permissions` inside the isolated worker zone |
| Trap | a tool call that needs approval is soft-denied and the run still exits 0, with a notice only on stderr |
| Quota | `agy usage --json` prints each limit, what is left and the reset time without starting a conversation. One observed shape (1.5.20, free account) [R]: `command.data.groups[].buckets[]` with `id`, `remaining_fraction`, `reset_time` |
| Plan limit, text | `Individual quota reached. ... Resets in 81h51m32s.` A bare `RESOURCE_EXHAUSTED (code 429)` with quota left is a different failure [R] |
| Paid overflow | purchased credits are spent past the quota only if overages are switched on: keep them off |

- **Size.** One user's own units, relayed twice. No usable figure.
- **Hazards [R].** A second `agy` process took over a live conversation of the first (1.5.17; fixes are listed for 1.5.25 and 1.5.28 and the issue is still open). Headless sessions that grew to about 180k to 240k input tokens were rejected with a bare 429 while quota stood at 79 to 100 %. When a background safety pre-check ran out of its own quota, quota fell about 2.6 times faster on one machine. Start at 1 session with short contexts; ceiling 2 once two processes are shown to stay apart.
- **Privacy [V].** Terms: "We use Interactions to evaluate, develop, and improve Google and Alphabet research, products, services and machine learning technologies... Google employees and contractors may access, view, review and use Interactions. Please don't submit confidential information". A setting ("Enable Telemetry", in the tool's settings) changes this preference; with it off, Google "still uses your data to provide the service, process any feedback and help keep Antigravity safe". No official text found says plainly that off means no training. Certain advanced models of other vendors inside Antigravity need telemetry on. Only the Gemini pool is used.
- **Terms [V].** Permitted: "running the unmodified Antigravity harness through its supported interfaces—such as ... calling it as a tool or subagent from another harness, using the Antigravity CLI in headless mode ...—is permitted." Prohibited: its tokens in other software; "repurposing the Antigravity harness to act as a raw model proxy for an external agent loop or inference backend"; "sharing, pooling, or reselling individual entitlements across multiple users". Sanction: "suspension of your Antigravity access with an appeal path". A Google collaborator confirmed in an issue thread that a coordinating agent delegating to parallel unmodified workers for one user fits the terms [R]. A separate pilot for use in other apps logs prompts and code: not used.

### 4.4 API credits and data terms

- The plans document included monthly API credits that must be claimed: Claude Ultra $200 (covers `claude -p` with an API key, not interactive use); ChatGPT Pro 100 $100 (does not cover Codex); Google AI Ultra $100 by one developer's report. About $400 a month in all. The design assumes zero.
- API data terms are stricter than the plans': Anthropic and OpenAI do not train on API data by default and keep it up to 30 days; Google does not use prompts from paid services to improve products, and whether promotional credit counts as paid is not stated.

## 5. Failure classes and the first-night table

Classes returned by an adapter's `classify`: `OK`, `QUOTA(resets_at)`, `THROTTLE`, `CONTEXT`, `AUTH`, `DENIED`, `REFUSED` (a model's safeguards), `HUNG`, `NO_ARTIFACT`, `ERROR`. Waiting times below are starting values of ours. M1 tests the rows that need neither a second family nor the release program; the others are tested in M2 and M3.

| Event | Detected by | Behaviour | Alert |
|---|---|---|---|
| Plan limit (`QUOTA`) | limit text or event; quota probe | no new leg for that vendor until the reset plus jitter; questions move to other families; state kept. If every provider waits, sleep to the earliest reset while the evaluator runs queued confirmations | if all wait |
| Limit with no reset time | bare failure, then probe | probe quota; if unknown, wait 30 minutes and double | if it persists |
| Throttle with quota left (`THROTTLE`) | 429 or "temporarily limiting" | back off for minutes, halve that vendor's sessions, do not resend at once | if it persists |
| Context too large (`CONTEXT`) | bare 429 on a large context | a fresh leg from files with a smaller brief | no |
| Clean exit, nothing produced (`NO_ARTIFACT`) | result validation | one continuation asking for the result, then requeue | no |
| Session silent (`HUNG`) | no event for a set time | end its process group, snapshot the files, requeue once. Parked legs are exempt | no |
| Same question fails twice | counter per question | stop it; do not loop all night | yes |
| Refusal by a model's safeguards (`REFUSED`) | refusal text | show the owner, who may reassign; never rephrase automatically | yes |
| Sign-in lost or token rotated (`AUTH`) | adapter | disable the provider; never attempt an automated sign-in | yes |
| Tool denied (`DENIED`) | `permission_denials`, stderr notice | quarantine the adapter | yes |
| API key or paid overflow detected | preflight | refuse to start legs | yes |
| Tool updated itself | version check, `hx doctor` | quarantine the adapter until `hx doctor` passes | yes |
| Supervisor killed, or host reboot | OS service manager | restart; adopt, collect or resubmit jobs by id; probe quota before any dispatch | if repeated |
| Host sleeps, or network lost | clock jump; failed probes | suspend leases; mark nothing hung from the clock jump; reconcile | if long |
| Card held by someone else | foreign process; queue heartbeat | wait, never compete; legs park; account work on stored trials goes on | after 60 minutes |
| A job lost | reconciliation by id | resubmit from the pinned binary | no |
| Instrument drift | history of the null copy | freeze acceptances until a null run explains it | yes |
| Two sessions, one file | separate clones | two patches meet only in a `combine` question | no |
| A leg tampers, or damages a sibling | zone permissions; clean-tree build | the action fails; the leg is ended | yes |
| Disk nearly full | watermark | stop new legs; delete closed clones and old raw streams | yes |
| Submit refused, or reply lost | release state machine | on `unknown`, search the public list for the tree hash before any retry; never retry blindly | yes |
| Everything stopped | a heartbeat checked from outside | one push message; a missed heartbeat is noticed | yes |

## 6. To verify in M0

`hx doctor` records a yes or no for each. Items marked (owner) need the account owner.

1. The three plan tiers; whether the Claude account is verified (owner).
2. The three training switches, and paid overflow, are off; whether the API credits were claimed (owner).
3. Each sign-in works, and stays valid, under the worker OS user. A Linux container cannot use sign-ins stored in the macOS Keychain.
4. The file drop works inside each tool's sandbox; sockets and commits are blocked or not, through `codex exec` and `agy`.
5. Which permission settings let a leg build and test in its clone without prompts, per tool.
6. Whether `rate_limit_event` appears in the `claude -p` stream (it is documented for the SDK); whether the status-line limits or `claude -p "/usage"` can be read headless.
7. Whether a Claude run that fails at the watchdog's cap still carries the structured reset time.
8. Whether `codex exec --json` carries rate-limit fields in the installed version; the exit codes of `codex` and `agy` at a plan limit.
9. Whether one `codex app-server` can hold several threads with separate working directories and sandboxes.
10. The shape of `agy usage --json` on the paid plan.
11. Whether two concurrent `agy` processes stay apart. The local help (1.6.3) lists `--no-server`, "Run with an embedded language server instead of attaching to or starting a shared server": test with and without it.
12. The setting that caps subagents in `codex` and in `agy`.
13. How web search is switched off in each tool.
14. The real concurrency ceiling per provider (experiment: raise by one a day while the throttle rate stays near zero).

## 7. Literature by question

### 7.1 Do more agents help?

| Source | Finding | Strength and transfer |
|---|---|---|
| [Swarm Scaling Laws] | One relay beat one long agent: median 882.5 against 925 cycles at $400 (n = 12 and 7). Four relays passed one only after about $350, "not statistically significant (p = 0.31–0.46)". 32 agents spent twice as much as 16 for no better score. At $100 one relay was far ahead of four. 1,027 continuous transcripts showed no major structural breakthrough after the first $20 | [M] one main task, exact cheap score, mostly one model. The article is days old and has no independent replication |
| [Paradigm 3] | Over 1,100 runs at equal tokens: teams about 6x faster and about 7 % worse. One agent restarted over 8 fresh sessions, keeping its files, beat teams: 97.0 % against 93.2 % and 41.9 % against 32.0 %. "No mixed team clearly outperformed the best single agent" | [M] the best controlled; run on subscriptions |
| [Studying swarms] | 112 runs on personal plans through the same three tools: a solo Codex beat both five-agent teams; the coordinator took about 10 % of tokens; 62 % of Claude, 37 % of Codex and 84 % of Gemini turns hit a 30-minute limit | [M] one run per cell, on plans totalling about $220 a month |
| [PACE audit] | 53 of 123 published wins of a team over one greedy pass vanish against repeated sampling | [M] a warning: always compare at equal cost |
| Towards a Science of Scaling Agent Systems | 260 configurations at matched tokens: mean effect of going multi-agent -0.3 %, range -70 % to +80.8 % | [M] short tasks; the fitted model explains little |
| When are parallel subagents effective for coding? | +1 to +5 points at 2.6 to 3.8x the cost; at equal cost the single agent is equal or better | [M] same tools as ours |
| CooperBench | Two agents on overlapping features: about half the success of one agent doing both; 68.6 %, 46.5 %, 30.0 % for 2, 3, 4 agents | [M] applies to shared edits of one solver |
| [Autonomous research] | On a GPU kernel, extra agents soon only added cost. Naming the dominant strategy and forbidding it worked; "be creative" did nothing | [M] simple loop |
| [Parallel agent teams] | Ten teams of ten beat 100 solo agents on 10 of 12 tasks; a manager made teams 14 to 37 % worse | [M] a small model; agents had their own evaluators |
| [Anthropic multi-agent] | 18 of 30 agents chose the same branch name; one queue drew 2.4 million requests for 117 accepted jobs | vendor's own account |
| [Cursor] | With agent-held locks, 20 agents had the throughput of "two or three"; a central integrator became a bottleneck | vendor's own account |
| [Orchestrator test] | Three orchestrators against one plain session: the one with model supervisors spent 53 to 56 % of its budget on them and stalled at merge | [M] two runs per tool; the page was read, not the full report |
| METR, capability update | Tasks with "very long feedback loops, very limited resources, or interaction channels mostly resulted in coordination overhead" | [M] "suggestive" |

### 7.2 Sessions, restarts and what the next worker inherits

| Source | Finding | Strength and transfer |
|---|---|---|
| [Fork-and-Flush] | 11 tasks at equal cost, normalised score: one long run 0.45, new chat only 0.55, branches only 0.57, both 0.71. Restarting without branching did worse than one long run on 4 of 11 tasks. A restart-on-stall rule failed in 15 of 25 runs; fixed restarts at 33 % and 66 % of budget worked | [M] exact scores; the old workspace was kept |
| Scaling Discovery Requires Forgetting | From the same stuck state: continue +1.4 %, restart +9.2 % (±6.9) for a team; +1.6 % against +4.5 % for one agent. 531 of 532 empty turns merely declared a plateau | [M] one cheap model; deletes all history |
| [Stateless Language Agents] | The harness keeps all history and writes a short brief for each fresh worker. Letting workers read all history and code ended 224 cycles worse (one run). An adviser's assignments helped in all four comparisons at 0.24 to 0.51 % of tokens | [M] |
| [Swarm Scaling Laws data] | A numeric stretch target was worth about as much as the reset (906 against 926.5, n = 4 and 12, separate studies). The chance that the next leg improves the best fell from 61 % to 40, 25 and 13 % after one, two and three or more failed legs. A fresh agent on a workspace of old tuning scripts made no breakthroughs against 27.8 % from a clean file, though final scores did not differ | [M] recomputed from the released data |
| [nanoclimb] | Its README says fixed cut-offs "amputate deep frontier rewrites", yet it also ships a hard ceiling per session | [V] |
| Elo-per-token | Splitting 100M tokens into three sessions beat one and ten | [M] the best length varies by task |

No study compared "code only" with "code plus a short list of measured facts" on real hardware. That is experiment E3.

### 7.3 The measuring instrument

| Source | Finding | Strength and transfer |
|---|---|---|
| [Accept rules] | Replayed on 480 real runs: one run against the incumbent mean keeps an identical candidate 45.8 % of the time; a fixed 5-run test 4.6 %; a test that peeks after each run 11.4 % | [M] |
| [Winner's curse] | A greedy loop's own score overstates the truth; only fresh runs never used for selection remove the bias. Stricter accept rules did not beat greedy over whole runs | [M] prompt loops, not timing |
| [AIRA2] | A fixed, hidden evaluation with separate final selection was worth about as much as going from 1 to 8 GPUs. Apparent overfitting was mostly evaluation noise | [M] machine-learning contests |
| [CompoundingKernel] | All GPU locks were held while the GPUs were about 13 % busy; moving builds and profiling out of the lock raised candidates per hour 3.6x. 32 % of best paths extended a version below 0.9x of the best at the time | [M] one team |
| [DuoDiscover] | A tested cheap proxy cut true evaluations by 83 %; an untested proxy scored below no proxy (66.91 against 69.68). Its fidelity test ignores pairs closer than 1 %. Its orchestrator was the largest single step (+6.4 points) | [M] single runs; our gains are about forty times under that 1 % |
| [AutoScientists] | Peers criticise proposals before compute: the target was reached in 34 experiments against 65 | [M] few runs |
| [Reward hacking] | 73.8 % of kernel optimisations on one benchmark improved the proxy without improving the real task | [M] abstract only, undated page |
| Infrathon | An agent compared 20 settings that all ran the same cached build; another timed an unchanged function of the same name | [M] cases |
| Muse Spark Open Kernel Challenge: Conclusion | "coding agents treated tolerances as a budget to spend" | [O] with counts |
| A 2020 study of running two versions at the same time (https://arxiv.org/abs/2001.05811) | It narrowed uncertainty about 5x on one benchmark family. It does not fit one card under a power limit; interleaving is the substitute, and that study used random interleaving as its weaker baseline | [M] |

### 7.4 Families, sharing and review

| Source | Finding | Strength and transfer |
|---|---|---|
| [Interaction Tax] | Independent proposals from mixed families gained; once they read each other's full solutions, variety collapsed in one round and debate turned negative | [M] the gain is not significant without one task; older models |
| [Correlated errors] | On one dataset, two models that are both wrong give the same wrong answer 60 % of the time, more so as models improve, even across companies | [M] |
| [Epistemic admission] | An uncontested false belief in a shared store was repeated in 97 to 99 % of probes; gating on the type of source cut false adoption to 6 to 9 % | [M] |
| [DeLM] | Two agents with shared context were 1.5 to 2.0x faster than one; without "who is working on what" they were slower than one (0.82 to 0.87x) | [M] |
| [Reviewers] | Asking a reviewer to explain and propose a fix raised one older model's rejection of correct code from 26 % to 73 % and from 36 % to 88 %; a newer model moved from 58.5 % to 62.3 % | [M] the prompt drives much of it |
| Multi-agent teams hold experts back | Free discussion ends 6 to 41 % below the best member | [M] |
| PERFOPT-Bench | Switching family was not reliably better than restarting the same one | [M] a pilot of 8 runs without controls |
| Prime Intellect, auto-nanoGPT | One family stopped by itself; another never stopped and ground one surface for hours; agents add parts and rarely prune | vendor's observation |

Not settled by any source: a mixed team of the three families against more copies of the best one, on long optimisation. That is experiment E4.

### 7.5 Release timing

- A study of 57 contests reasons that a contestant who knew an entry was disruptive should submit it as late as possible, and finds such entries arrive evenly over time, perhaps because teams cannot tell in advance (https://g-marshall.github.io/kaggle1.pdf) [M, indirect].
- A field experiment on a programming contest: open intermediate results steer everyone towards improving existing solutions and narrow the search (https://econpapers.repec.org/RePEc:eee:respol:v:44:y:2015:i:1:p:4-19) [M, abstract only].
- No study of release timing against copying rivals was found. The release rule rests on one release of ours.

## 8. Tools surveyed

None was run; each row is the project's own description.

| Need | Tool | Verdict |
|---|---|---|
| Relay harness | nanoclimb | ideas only: state on the host, clean copies, an evaluation command that talks to the host, target tiers. It budgets in dollars, promotes on single scores, has no lock around the evaluator and copies sign-in credentials into worker homes |
| Mixed-family runners | Scion; CAO | the most complete found. Neither documents quota routing; the first extracts a vendor token from the keyring, the second leans on parsing terminal screens. Not adopted |
| Durable board | Hermes Agent's board; Beads | copy the pattern (claim, heartbeat, reclaim, circuit breaker), not the tool |
| Keep-or-revert loop | pi-autoresearch | reference for comparing a gain with the noise floor |
| Subscription-only safety | duo-orchestrator | reference for stripping API keys and blocking paid overage; too small to depend on |
| Job queue | pueue; expq | not needed: one table and one lock file. Interleaving exists nowhere and must be ours |
| Open agent tools with plan sign-ins | several | they put a plan sign-in behind their own loop, which the terms in section 4 appear to rule out for Google and Anthropic |

Check licences before copying code: one session manager is AGPL, and two tools carry riders that grant no rights to named model vendors.

Not found anywhere in the search (absence from a search is not proof of absence): quota routing across the three plans by remaining quota and reset time; an evidence ledger with statistical gates tied to one scarce GPU; interleaved baseline and candidate measurement as a queue primitive; confidentiality classes per provider; release timing against rivals.

## 9. References

### Research

- [Swarm Scaling Laws] https://www.paradigm.xyz/writing/swarm-scaling-laws
- [Swarm Scaling Laws data] its released runs, as recomputed by us: https://github.com/paradigmxyz/nanoclimb/releases/tag/experimental-runs-v1
- [nanoclimb] https://github.com/paradigmxyz/nanoclimb
- [Paradigm 3] Swarms do not yet raise the roof: https://www.paradigm3.org/research/swarms/
- [Studying swarms] an author's notes: https://basecase.vc/notes/studying-swarms/
- METR, capability update: https://metr.org/blog/2026-11-20-q4-2026-capability-update/
- [Fork-and-Flush] https://arxiv.org/abs/2610.07447
- Scaling Discovery Requires Forgetting: https://arxiv.org/abs/2610.20563
- [Stateless Language Agents] https://arxiv.org/abs/2610.07625
- Elo-per-token: https://arxiv.org/abs/2609.15309
- [Accept rules] https://arxiv.org/abs/2612.15967
- [Winner's curse] https://arxiv.org/abs/2610.09239
- [AIRA2] https://arxiv.org/abs/2603.26499
- [CompoundingKernel] https://arxiv.org/abs/2611.19230
- [DuoDiscover] https://arxiv.org/abs/2610.17184
- [AutoScientists] https://arxiv.org/abs/2605.28655
- [PACE audit] https://arxiv.org/abs/2611.17610
- Towards a Science of Scaling Agent Systems: https://arxiv.org/abs/2512.08296
- When are parallel subagents effective for coding?: https://arxiv.org/abs/2611.33893
- CooperBench: https://arxiv.org/abs/2601.13295
- [Autonomous research] On the science of autonomous research: https://arxiv.org/abs/2612.15488
- [Parallel agent teams] https://arxiv.org/abs/2611.09798
- [Simple baselines] Simple Baselines are Competitive with Code Evolution: https://arxiv.org/abs/2602.16805
- [Interaction Tax] https://arxiv.org/abs/2608.23541
- [Correlated errors] https://arxiv.org/abs/2506.07962
- [Epistemic admission] Epistemic admission in shared memory: https://arxiv.org/abs/2609.30813
- [DeLM] https://arxiv.org/abs/2606.10662
- [Reviewers] Are LLMs reliable code reviewers?: https://arxiv.org/abs/2603.00539
- Multi-agent teams hold experts back: https://arxiv.org/abs/2602.01011
- PERFOPT-Bench: https://arxiv.org/abs/2607.07744
- Infrathon: https://arxiv.org/abs/2611.11995
- [Reward hacking] Reward hacking in self-improving code agents (abstract only): https://iclr.cc/virtual/2026/10018648
- A 2020 study of running two versions at the same time: https://arxiv.org/abs/2001.05811
- [Orchestrator test] https://research.sideofmydesk.com/edition-2/
- [Cursor] Scaling agents: https://cursor.com/blog/scaling-agents
- [Anthropic multi-agent] https://www.anthropic.com/research/multiagent-systems
- Muse Spark Open Kernel Challenge: Conclusion: https://www.paradigm.xyz/writing/muse-spark-open-kernel-challenge-conclusion
- Prime Intellect, auto-nanoGPT: https://primeintellect.ai/auto-nanogpt

### Vendor pages (read 2026-12-24)

- Claude Code: headless https://code.claude.com/docs/en/headless ; authentication https://code.claude.com/docs/en/authentication ; errors https://code.claude.com/docs/en/errors ; status line https://code.claude.com/docs/en/statusline ; environment variables https://code.claude.com/docs/en/env-vars ; subagents https://code.claude.com/docs/en/sub-agents ; agent view https://code.claude.com/docs/en/agent-view ; SDK messages https://code.claude.com/docs/en/agent-sdk/typescript ; data usage https://code.claude.com/docs/en/data-usage ; legal https://code.claude.com/docs/en/legal-and-compliance
- Claude plans: Ultra https://support.claude.com/en/articles/17728952 ; Fable limits https://support.claude.com/en/articles/15424964 ; one pool https://support.claude.com/en/articles/11647753 ; plan use by `claude -p` https://support.claude.com/en/articles/15036540 ; API-key precedence and usage credits https://support.claude.com/en/articles/11145838 ; holiday usage https://support.claude.com/en/articles/19096155 ; API credits https://support.claude.com/en/articles/17154008
- Anthropic terms: https://www.anthropic.com/legal/consumer-terms ; https://www.anthropic.com/legal/aup
- Codex: non-interactive mode https://learn.chatgpt.com/docs/non-interactive-mode ; app-server https://learn.chatgpt.com/docs/app-server ; sign-in on runners https://learn.chatgpt.com/docs/auth/ci-cd-auth ; subagents https://learn.chatgpt.com/docs/agent-configuration/subagents ; pricing and limits https://learn.chatgpt.com/docs/pricing ; cloud https://learn.chatgpt.com/docs/cloud
- OpenAI: terms https://openai.com/policies/row-terms-of-use/ ; data controls https://help.openai.com/en/articles/5722486 ; Pro limits https://help.openai.com/en/articles/20001625 ; API credits https://developers.openai.com/api/docs/guides/chatgpt-api-credits.md ; API data https://developers.openai.com/api/docs/guides/your-data
- Antigravity: headless https://antigravity.google/docs/cli/headless ; usage command https://antigravity.google/docs/cli/commands/usage ; plans https://antigravity.google/docs/plans ; plan changes https://antigravity.google/blog/changes-to-antigravity-plans ; changelog https://antigravity.google/docs/changelog ; terms https://antigravity.google/terms
- Gemini CLI and consumer plans: https://developers.google.com/gemini-code-assist/docs/deprecations/code-assist-individuals
- Google: API terms https://aistudio.google.com/docs/terms ; API credits by plan, a developer's report: https://flaviocopes.com/google-ai-ultra-api-credits.md

### User reports and measurements

- Claude plan size: https://wokey.ai/claude-pro-vs-max ; https://finopsllm.com/research/claude-max-20x-vs-5x-weekly-limit
- Claude concurrency log: https://github.com/anthropics/claude-code/issues/96872
- Codex plan size: https://finopsllm.com/research/chatgpt-pro-100-real-codex-multiplier ; https://wokey.ai/codex-usage-limits
- Codex throttling and limit fields: https://github.com/openai/codex/issues/42685 ; https://github.com/openai/codex/issues/41702 ; https://github.com/openai/codex/issues/63861 ; https://github.com/openai/codex/issues/65205 ; https://github.com/tumpel/supervisor/issues/174 ; https://github.com/pingdotgg/t3code/issues/27773
- Antigravity: orchestration and terms https://github.com/google-antigravity/antigravity-cli/issues/2065 ; conversation taken over https://github.com/google-antigravity/antigravity-cli/issues/1935 ; large contexts https://github.com/google-antigravity/antigravity-cli/issues/2799 ; pre-check quota https://github.com/google-antigravity/antigravity-cli/issues/1886 ; usage shape https://dev.to/its-tahir/antigravity-said-individual-quota-reached-so-i-mapped-the-quota-for-every-plan-and-tested-agys-257b

### Tools

- Scion https://github.com/GoogleCloudPlatform/scion ; CAO https://github.com/awslabs/cli-agent-orchestrator
- Hermes Agent https://github.com/NousResearch/hermes-agent ; Beads https://github.com/gastownhall/beads
- pi-autoresearch https://github.com/davebcn87/pi-autoresearch ; duo-orchestrator https://github.com/vitorvnascimento/duo-orchestrator
- pueue https://github.com/Nukesor/pueue ; expq https://github.com/laevatin/expq

## 10. Contested points and how they were settled

Three designs and three critiques preceded the issue. Where they disagreed:

| Point | Choice | Why |
|---|---|---|
| First milestone | the instrument alone, with a first panel and `hx chance`; tool checks beside it | instrument error was our largest loss, and it is useful with no agent |
| Unit of evidence | the job; looks after 2, 4 and 8 | counting rounds accepted about 20 % of worthless candidates in simulation |
| Per-job error | plan with 0.25, measure in M0 | seven byte-identical copies gave 0.23; the larger figure rests on two single readings |
| The null copy | sets the error bar, is pooled as control, never voids a job | voiding at one standard error would discard a third of honest jobs |
| Price before every build? | a default for long builds, not a gate | a 2-minute patch is its own price |
| A low ceiling | lowers priority; closes only what the arm removed | one closure on a ceiling arm was false |
| A level reading on a known blind spot | `rider`: carried in a release, no credit | one such piece read level on our card and may have gained officially (three single runs, not a verdict) |
| Predicted counter did not move | recorded, never blocks | one real gain had the wrong stated mechanism |
| Agent channel | file drop, harness commits, local clones | sockets and commits fail in one tool's sandbox |
| Worker zone | a separate OS user; a virtual machine as fallback | the research leaves it open, so the simpler one first |
| Codex back end | `exec` for legs, the app-server for quota | one serial leg matches the vendor's advice; the evidence is silent, so the simpler one |
| Fleet at start | one, then one per family, two card lanes | quota and card both point to the low end |
| Builders per question | two; every free leg from a ceiling of 3 units | several builders on one priced question is what found pieces |
| Kinds of work | four templates: account, build, lift, combine | fewer kinds, same rules; a kind is a text file |
| Queue order | lifts before ceiling arms | a lift loses value by the minute; a ceiling does not |
| When families exchange | cards at the end of a leg, embargoed until the verdict; the board is visible | variety collapses on shared solutions; without peer status two agents are slower than one |
| What Gemini sees | public trees only; it hands back a patch and gets no price | the vendor's own wording on confidential information |
| Release rule | a chance with a bad-draw term; 80 %, or 50 % when waiting is computed to be worse | a fixed gate ignores a bar under pressure; below 50 % a failed release only helps rivals |
| Who releases | the owner, one tree hash, with expiry and optional condition; a standing rule off by default | it keeps the night window without dropping the decision |
| Unattended limit | lease and stop file | a few lines each, and two vendors leave the question open |
| Pacing | the per-window formula, plus a per-leg cap for the first ten legs of a kind | the median cost per kind has no data in the first week |
| Control experiment | win two of three 24-hour blocks, lose none, a tie goes to the relay; family yield measured first | weaker marks pass by luck a quarter of the time or more; the control must be the strongest family |
| Test problems | the toy pack for the judge and the night tests; a simulator pack in M4 | M0 must stay three days |
| Milestone dates | only M0 has a budget | no source for the others |

## 11. Interfaces in detail

### 11.1 The pack

```toml
# pack.toml
editable = ["solver/**"]
[build]
cmd = "./build"
needs = "toolchain"      # none | toolchain | any_gpu | evaluator
[check]
cmd = "./check"
needs = "any_gpu"        # "evaluator" makes it a short job in the same queue
[run]
cmd = "./run"            # prints one JSON trial: score, set-up time, path taken, counters
needs = "evaluator"
timeout_s = 120          # illustrative
[official]
cmd = "./official"       # read (bar, step, public list) | submit | wait
max_in_flight = 1
```

A pack also holds the contract and the contest's rules, the protocol constants (rounds per job, lead-in, temperature gate), the standing counters to run when a base is adopted, the instrument's known blind spots, the export allow-list and the smallest gain worth keeping.

### 11.2 The file drop

`./ask <verb>` writes the request under a temporary name and renames it. The answer file is written at once and replaced when the work ends. A repeated request id returns the same answer.

```jsonc
// outbox/7f3a.json
{"v":1,"id":"7f3a","verb":"measure","question":"q12","kind":"candidate","note":"..."}   // kind: candidate | ceiling | trace
// inbox/7f3a.json, within seconds
{"v":1,"id":"7f3a","status":"queued","job":"j31","commit":"9f2c..."}
// inbox/7f3a.json, when the job ends
{"v":1,"id":"7f3a","status":"done","job":"j31","outcome":"continue","mean":0.30,"se":0.18,"jobs_used":2}
```

| Verb | Effect |
|---|---|
| `check` | snapshot, clean build and exactness; no timed run |
| `measure` | snapshot, commit, check, then a job. `ceiling` marks the build non-exact for ever: it can never become a candidate or enter a release. `trace` never enters a verdict |
| `runs` | query stored trials, read only, filtered by class |
| `facts` | read claims by topic, filtered by class and base |
| `note` | post a claim, stored as `guessed` or `derived` with the leg as source |
| `done` | hand in `result.json`; the harness rebuilds from the named commit. With `state: waiting` it parks the leg until its job ends |

### 11.3 States

- **Job:** `queued > building > checking > ready > running > done`, or `refused` (build, exactness, path), or `void` (a recorded fault). Only `running` holds the card.
- **Leg:** `starting > running > waiting > running > closed`, or `lost` with a class from section 5. A `waiting` leg holds no provider slot and its ceiling clock stops.
- **Release:** `staged > approved > sent > accepted / refused / unknown`.

### 11.4 The adapter

```
preflight()         -> ok | refusal(reason)     # version, sign-in, billing guard, clearance attestation
probe_quota()       -> [window, used_fraction, resets_at, source]
start(leg)          -> handle                   # brief file, clone, model, ceilings
events(handle)      -> normalised stream (text, tool, usage, limit, end)
resume(handle, msg) -> continue the same session, inside one leg only
stop(handle)        -> terminate the process group
classify(handle)    -> OK | QUOTA(resets_at) | THROTTLE | CONTEXT | AUTH | DENIED | REFUSED | HUNG | NO_ARTIFACT | ERROR
```

## 12. Checked

Checked on 2026-12-24 by a separate reader against our research files and our private retrospective, including the corrections written into it.

**What was checked**

- **Links.** All 104 distinct links in the two files appear in the research files. They were not opened again for this check.
- **Quotations and commands.** Every quotation from a source was matched by program to the research text. Vendor commands and flags were matched to the research, and the main flags also to the local help of `claude` 2.1.358, `codex` 0.177.4 and `agy` 1.6.3. No model was called.
- **Codex sandbox.** The check in section 4.2 was repeated in a plain clone: sockets and git writes refused, file write allowed. It was not repeated through `codex exec`, nor for `agy`.
- **Statistics.** The verdict table, the 15 % false-accept figure, the 20 % and 12 % figures for the round-based rule, the best-of-many figures and the margins for an 80 % chance were simulated or computed again. All agree within one point, or 0.1 jobs.
- **Field figures.** Compared with the retrospective. Three are not in it and come from other notes of ours: the equal number of sceptics and designers, the eight builders of the second case in section 2.2, and the later explanation of the -0.42 reading.
- **Publishability.** Both files were searched for names of people, accounts, teams, hosts and clusters, addresses, local paths, submission ids and unpublished technical leads.

**What was changed**

| Subject | Change |
|---|---|
| Copy speed of our release | "five or six teams within 45 minutes" replaced: three teams at about 25 minutes, six within about an hour and a half. Our counts at 45 minutes disagree |
| Time to lift a public piece | first timing (11 to 14 minutes) separated from a settled figure (28 to 40 minutes) |
| "Our largest step", "largest source of gain" | limited to the period after the first day, whose steps were larger; the reason for the reopening is given as our notes' explanation |
| The field's chance per hour (2 % to 11 %) | labelled as a calculation that was not re-checked, not a field record |
| The calibration panel | "never run" softened to "not recorded as run" |
| Which briefs produced | limited to what the lane notes show, since most briefs were not kept |
| A piece level on our card | "well above zero officially" softened: three single runs, not a verdict |
| The team audit (53 of 123) | the comparison is with a single greedy pass, not with one agent in general |
| Retention of conversations | 30 days is documented for Anthropic; no period was found for the ChatGPT plan |
| A sleeping session holding a claim | relabelled from vendor documentation to our opinion |
| Open tools with plan sign-ins | "rule out" softened to "appear to rule out" |
| Uncertainty of the spread | twenty null jobs give about 16 %, not a quarter; seven give about 29 % |
| M0 | the `calibration` table added, since test 11 needs it |
| M1 | the first-night table limited to rows that need no second family and no release program |
| M3 | the panel needs at least five trees for the "4 of 5" test; M0 builds four |
| Job allowance | the later looks at a candidate do not count, otherwise no verdict could finish |
| Parking a leg | given a place in the file drop (`done` with `state: waiting`) |
| Sample reply in section 11.2 | its numbers now agree with the verdict rule |
| Names and wording | two authors' names removed; a few field notes made more general |

**Not resolved here**

- Everything in section 6. In particular, whether two `agy` processes stay apart, whether the sign-ins work under a separate OS user, and how web search is switched off.
- What the terms of Anthropic and OpenAI mean for round-the-clock use.
- The origin categories in section 2.2 and all counts of card jobs are one reader's work.
- The figures are rounded, but someone who followed the benchmark could still recognise it, and us, from the timing of our release. Whether to publish before the contest ends is the owner's decision.
