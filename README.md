# swarmness

swarmness is a harness that lets a handful of coding agents from three model families (Claude, GPT, Gemini) work toward a goal that its owner states in plain language, once that goal has a charter and a judge that a program has tested and the owner has locked.

- It runs on three flat-rate subscriptions, with no API spend.
- Its core is a **measuring service**, not an orchestrator: plain programs own the scarce evaluator, the statistics, the memory, the privacy wall and the release.
- Agents propose, build and ask for measurements. No agent can edit a verdict.
- An agent is a short, disposable session (a *leg*) of a vendor's official, unmodified command-line tool. All state lives in files, so another family can continue from the files alone.
- A goal plugs in as a *pack*: a `pack.toml`, four executables, and two optional ones for a goal that acts in the world. The core knows no problem.
- The command is called `hx`. That is a placeholder name.
- The harness must prove that it beats one restarting agent on the same machine hours, or fall back to that agent.

## Status

**A first version for one person, on a Mac.** `hx` opens one window: connect the accounts you have, say what you want in the current project, and leave. One agent, the keeper, talks with you, gives the work to others, builds the instruments it needs (something that measures, a queue, a watch, a page for you), and hands over the result as a new branch, or as a folder beside a project without git.

The measuring service of the specifications, for hard problems with a scarce evaluator, is written in Rust in the same repository and has its own commands (`hx --help`). It has not run on a real problem unattended.

Amended by D42 to D58 (any-goal judges). The first kind of goal is the founding one: exact improvements to a hard problem with a numeric score. Other goals are specified in [docs/spec/11-goals-and-judges.md](docs/spec/11-goals-and-judges.md) and built in [M5](docs/milestones/M5.md); for them the agents also propose and build the judge, and never decide with it. The harness promises no outcome in the world and never fakes a metric.

Amended by D59 to D64 (strategic partner and owner loop). For open-ended goals, an optional owner-side strategic partner (*strategist*), a read-only team feed (`hx feed`), and one-way isolated owner 1-on-1 debriefs (`hx leg debrief`) sit strictly above the ledger without placing a manager inside the execution loop. Specified in [docs/spec/12-strategist-and-owner-loop.md](docs/spec/12-strategist-and-owner-loop.md) and built in [M6](docs/milestones/M6.md); off by default.

## Install

It needs a Mac, a current stable Rust, git, and at least one of the vendors' tools (`claude`, `codex`, `agy`).

```sh
cargo install --path crates/hx-cli
cargo install --path crates/hx-bench --bin hx-ask-goal
```

Both programs must end up in the same folder. Then, in the folder of a project, type `hx`. Its own files go to `~/.hx`, or to `$HX_ROOT`.

- Agents work under your own user with full access: they can read, change and delete anything you can, and the network is open. Nothing asks you first. They work in copies of your project, and the result comes as a new branch.
- Switch off paid extra usage in the settings of each account first: hx cannot do that for you.
- Once you have said what you want, the window has parts: Chat, Workers, Instruments, Accounts, Settings. Tab goes to the next one, or press it with the mouse. The chat shows what the keeper says and does, and Ctrl+O shows all of it; beside it, or under it in a narrow window, are the workers and how much of each account is used.
- `Accounts` says which accounts hx may use, also during work. `Keeper`, in the settings, says who the keeper is: the account, the model and the effort. Both count for every project.
- The work goes on without the window. The Mac does not go to sleep by itself while something is at work or planned. `Stop` in the settings ends both.
- Esc stops the keeper until you write again. Esc twice goes back to something you said, the goal too, and you say it in other words: the keeper forgets what came after it, and the workers and their work stay. Shift and Enter is a new line where the terminal can tell it from Enter, else Ctrl+J.
- The work also goes on when you log in again. For that, hx writes one file when you open it on an open goal: `~/Library/LaunchAgents/dev.swarmness.hx.plist`. It starts the goals that are open and not stopped, and nothing else. Delete the file when you remove hx; while you use hx, it comes back the next time you open a goal. With `$HX_ROOT` set, hx writes no such file.

## How to build on it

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
| [docs/spec/11-goals-and-judges.md](docs/spec/11-goals-and-judges.md) | any goal: the charter, judges that legs build, origins, taste, the world, the actuator |
| [docs/spec/12-strategist-and-owner-loop.md](docs/spec/12-strategist-and-owner-loop.md) | optional owner-side strategic partner, unsteered lane, team feed and 1-on-1 debriefs |
| [docs/spec/open-questions.md](docs/spec/open-questions.md) | what is undecided, and what must be verified in M0 |
| [docs/decisions.md](docs/decisions.md) | decisions D1 to D41 of the founding issue, and D42 to D64 taken since, which win on the points where they amend it |
| [docs/glossary.md](docs/glossary.md) | terms |
| [docs/experiments.md](docs/experiments.md) | experiments E0 to E9, which the harness runs on itself |
| [docs/milestones/](docs/milestones/README.md) | M0 to M6, with numbered acceptance tests and `issues.json` |
| [packs/toy/](packs/toy/README.md) | the toy pack: synthetic noise and planted gains, no GPU needed; and the two toy packs of M5 |
| [fixtures/](fixtures/README.md) | recorded data the tests replay |

## The constraints in five lines

1. Three flat-rate plans, no API spend, one account per vendor, official tools unmodified, paid overflow off.
2. One scarce, noisy evaluator that other people also use. Only the timed run may hold it.
3. Vendor terms leave round-the-clock use undefined at two of three vendors: small fleet, reserve, owner's lease, stop switch.
4. Whatever is published can be copied within one official queue length, so knowledge has a class and only the owner releases.
5. This repository is written to be public and holds no problem data (when to open it is [the owner's decision](docs/spec/open-questions.md#q12)). Each real pack and its ledger live in a private repository.
