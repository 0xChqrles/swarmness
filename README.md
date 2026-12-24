# swarmness

swarmness is a harness that lets a handful of coding agents from three model families (Claude, GPT, Gemini) search for exact improvements to a hard, measurable problem.

- It runs on three flat-rate subscriptions, with no API spend.
- Its core is a **measuring service**, not an orchestrator: plain programs own the scarce evaluator, the statistics, the memory, the privacy wall and the release.
- Agents propose, build and ask for measurements. No agent can edit a verdict.
- An agent is a short, disposable session (a *leg*) of a vendor's official, unmodified command-line tool. All state lives in files, so another family can continue from the files alone.
- A problem plugs in as a *pack*: a `pack.toml` and four executables. The core knows no problem.
- The command is called `hx`. That is a placeholder name.
- The harness must prove that it beats one restarting agent on the same machine hours, or fall back to that agent.

## Status

**Specification complete, no code yet.** Every command described here is a design, not something you can run. The implementation language is the builder's choice.

## How to start

1. Read [the founding issue](docs/FOUNDING_ISSUE.md): sections 1 to 4, 7 and 14 first.
2. Open [docs/milestones/M0.md](docs/milestones/M0.md) and build it. M0 is the instrument alone: a budget of three days, and no agent is started.
3. Its first task, whatever else is decided, is to export the stored trials, null runs and the public submission list to `fixtures/` in the **private** pack repository, with a loader. Much of that record sits in a temporary folder.
4. Look at [the open questions](docs/spec/open-questions.md): some can only be answered by the owner, and `hx doctor` blocks M1.

Coding agents working in this repository start from [AGENTS.md](AGENTS.md).

## Map

| Path | What it holds |
|---|---|
| [docs/FOUNDING_ISSUE.md](docs/FOUNDING_ISSUE.md) | the settled design. It wins over every other file |
| [docs/EVIDENCE.md](docs/EVIDENCE.md) | sources, per-provider reference, failure table, statistics, interface shapes |
| [docs/spec/00-overview.md](docs/spec/00-overview.md) | summary, the problem, goals and non-goals, constraints |
| [docs/spec/01-architecture.md](docs/spec/01-architecture.md) | the three zones, the five parts, the file drop |
| [docs/spec/02-data-model.md](docs/spec/02-data-model.md) | event log, blob store, SQLite view, records |
| [docs/spec/03-pack-interface.md](docs/spec/03-pack-interface.md) | `pack.toml` and the four executables |
| [docs/spec/04-measuring-service.md](docs/spec/04-measuring-service.md) | queue, job shape, judge, calibration |
| [docs/spec/05-work-lifecycle.md](docs/spec/05-work-lifecycle.md) | questions, prices, legs, stacks, scheduling rules |
| [docs/spec/06-adapters.md](docs/spec/06-adapters.md) | one adapter per vendor tool |
| [docs/spec/07-quota.md](docs/spec/07-quota.md) | budgeting, detecting limits, waiting |
| [docs/spec/08-privacy-and-release.md](docs/spec/08-privacy-and-release.md) | classes, export, chance to pass, release rule |
| [docs/spec/09-owner-controls.md](docs/spec/09-owner-controls.md) | the `hx` commands, alerts, morning view |
| [docs/spec/10-risks-and-terms.md](docs/spec/10-risks-and-terms.md) | risks, and what the vendors' terms say |
| [docs/spec/open-questions.md](docs/spec/open-questions.md) | what is undecided, and what must be verified in M0 |
| [docs/decisions.md](docs/decisions.md) | decisions D1 to D41 in one table |
| [docs/glossary.md](docs/glossary.md) | terms |
| [docs/experiments.md](docs/experiments.md) | experiments E0 to E6, which the harness runs on itself |
| [docs/milestones/](docs/milestones/README.md) | M0 to M4, with numbered acceptance tests and `issues.json` |
| [packs/toy/](packs/toy/README.md) | the toy pack: synthetic noise and planted gains, no GPU needed |
| [fixtures/](fixtures/README.md) | recorded data the tests replay |

## The constraints in five lines

1. Three flat-rate plans, no API spend, one account per vendor, official tools unmodified, paid overflow off.
2. One scarce, noisy evaluator that other people also use. Only the timed run may hold it.
3. Vendor terms leave round-the-clock use undefined at two of three vendors: small fleet, reserve, owner's lease, stop switch.
4. Whatever is published can be copied within one official queue length, so knowledge has a class and only the owner releases.
5. This repository is written to be public and holds no problem data (when to open it is [the owner's decision](docs/spec/open-questions.md#q12)). Each real pack and its ledger live in a private repository.
