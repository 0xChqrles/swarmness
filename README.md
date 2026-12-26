# swarmness

A harness for one person on a Mac. In the folder of a project you type `hx`, say what you want, and leave. One agent, the keeper, talks with you, gives the work to others, builds the instruments it needs (something that measures, a queue, a watch, a page for you), and hands over the result as a new branch, or as a folder beside a project without git.

- **Any goal**: a feature, a proof, a book, a faster kernel. `hx` knows none of them. It gives capable models a few basic tools and gets out of the way.
- **Your own accounts**: Claude, ChatGPT and Antigravity, several of each if you have them, through the vendors' official programs. No API key and no paid extra usage.
- **It goes on by itself** until the goal is met, you stop it, or something blocks the work.

It is an early version, made for its owner.

## Install

It needs a Mac, a current stable Rust, git, and at least one of the vendors' tools (`claude`, `codex`, `agy`).

```sh
cargo install --path crates/hx-cli
cargo install --path crates/hx-bench --bin hx-ask-goal
```

Both programs must end up in the same folder. Then, in the folder of a project, type `hx`. Its own files go to `~/.hx`, or to `$HX_ROOT`.

- Agents work under your own user with full access: they can read, change and delete anything you can, and the network is open. Nothing asks you first. They work in copies of your project, and the result comes as a new branch.
- Switch off paid extra usage in the settings of each account first: hx cannot do that for you.
- Once you have said what you want, the window has parts: Chat, Workers, Instruments, Accounts, Settings. Tab goes to the next one, or press it with the mouse. The chat shows what the keeper says and does, and Ctrl+O shows all of it; beside it, or under it in a narrow window, are the workers and how much of each account is left.
- `Accounts` says which accounts hx may use, also during work. `Keeper`, in the settings, says who the keeper is: the account, the model and the effort. Both count for every project.
- The work goes on without the window. The Mac does not go to sleep by itself while something is at work or planned. `Stop` in the settings ends both.
- Esc stops the keeper until you write again. Esc twice goes back to something you said, the goal too, and you say it in other words: the keeper forgets what came after it, and the workers and their work stay. Shift and Enter is a new line where the terminal can tell it from Enter, else Ctrl+J.
- The work also goes on when you log in again. For that, hx writes one file when you open it on an open goal: `~/Library/LaunchAgents/dev.swarmness.hx.plist`. It starts the goals that are open and not stopped, and nothing else. Delete the file when you remove hx; while you use hx, it comes back the next time you open a goal. With `$HX_ROOT` set, hx writes no such file.

What the vendors' terms say about such use, and what they leave open, is in [docs/spec/terms.md](docs/spec/terms.md). The risk is yours.

## More

| | |
|---|---|
| [docs/spec/](docs/spec/README.md) | how it works |
| [docs/decisions.md](docs/decisions.md) | what was decided, and why |
| [AGENTS.md](AGENTS.md) | for whoever works on the code |
| [docs/FOUNDING_ISSUE.md](docs/FOUNDING_ISSUE.md), [docs/EVIDENCE.md](docs/EVIDENCE.md) | a record of the first design, a measuring service, which was dropped |
