# Specification

How `hx` works, in the order to read it. A detail marked PROPOSED was a builder's choice, often a number: change it when something else is better, here and in the code at once.

| File | What it says |
|---|---|
| [window.md](window.md) | what the owner sees and can do |
| [keeper.md](keeper.md) | how a goal is worked on: what the engine does in one pass, what wakes the keeper, what an agent can ask of hx |
| [instruments.md](instruments.md) | the versions of the project, and the programs that the keeper builds |
| [accounts.md](accounts.md) | connecting and selecting accounts, and which one serves |
| [tools.md](tools.md) | how `claude`, `codex` and `agy` are started and read, and what is known of their limits |
| [processes.md](processes.md) | what runs on the computer, and how the window reaches the engine |
| [records.md](records.md) | the ledger of a goal and its events |
| [terms.md](terms.md) | what the vendors' terms say and leave open |

## Words

| Word | Meaning |
|---|---|
| owner | the person whose computer, accounts and goals these are |
| goal | what the owner wants, in their words. A project has one open goal at most |
| draft | a goal that the owner and the keeper still work out. The owner starts it |
| keeper | the agent that stays with a goal and talks with the owner |
| worker | an agent that does one task |
| session | one run of a vendor's tool, as the keeper or as a worker |
| task | what the keeper asks of a worker, `t3` |
| version | the files of the project as a worker left them, `t3.2`. `t0` is the start |
| instrument | a folder of programs that the keeper built to help with the work |
| call, service | one start of an instrument's `run`, and its `serve` that hx keeps running |
| engine | the process that works on a goal, with or without a window |
| home | the folder of one goal, below `~/.hx/goals` |

In the code and in the records the engine is also called `supervisor`, and a session to start `leg`: names from before 2026-12-27.
