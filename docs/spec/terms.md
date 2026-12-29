# What the vendors' terms say

This is not legal advice, and not a statement that any use is permitted. Two of the three vendors leave use around the clock open, and no file here may say otherwise. The risk is the owner's.

The pages were read on 2026-12-24. They are mostly undated, and several were read through a summary, so a quotation may not be exact to the letter: read the page before you rely on one. [V] is a vendor's own page, [R] a user's report. The sources are in [EVIDENCE.md](../EVIDENCE.md).

What `hx` does about it: it runs the official programs unmodified, on the owner's own sign-ins, for one person on their own computer. It hands no sign-in to anything, hides nothing from a vendor, and never switches on paid extra usage. Where that is on, it [stops before the end of the plan](accounts.md#paid-usage), which is no guarantee that nothing is billed. Several accounts of one vendor in one swarm are the owner's decision ([decisions](../decisions.md)).

## Google (Antigravity)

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

## Anthropic (Claude Code)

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

## OpenAI (Codex)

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

## Side by side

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
