# swarmness

A harness for one person, on a Mac or on Linux. In the folder of a project you type `hx` and say what you want. One agent, the keeper, works the goal out with you. When it is right you type `/start`, and leave: it gives the work to others, builds the instruments it needs (something that measures, a queue, a watch, a page for you), and hands over the result as a new branch, or as a folder beside a project without git.

- **Any goal**: a feature, a proof, a book, a faster kernel. `hx` knows none of them. It gives capable models a few basic tools and gets out of the way.
- **Your own accounts**: Claude, ChatGPT and Antigravity, several of each if you have them, through the vendors' official programs. No API key, and hx never switches on paid extra usage.
- **It goes on by itself** until the goal is met, you stop it, or something blocks the work.

It is an early version, made for its owner.

## Install

It needs a Mac or Linux, a current stable Rust, a C compiler, git, and at least one of the vendors' tools (`claude`, `codex`, `agy`).

```sh
cargo install --path crates/hx-cli
cargo install --path crates/hx-bench --bin hx-ask-goal
```

Both programs must end up in the same folder. Then, in the folder of a project, type `hx`. Its own files go to `~/.hx`, or to `$HX_ROOT`.

- Agents work under your own user with full access: they can read, change and delete anything you can, and the network is open. Nothing asks you first. They work in copies of your project, and the result comes as a new branch. Before `/start` the keeper reads your own folder: it is asked to change nothing there, and nothing stops it.
- Where paid extra usage is on for an account, as it can be for one of a company, hx says so and stops at 10 % left of the plan until that starts again. That is no guarantee: an answer that is under way can still pass the limit and be billed. Only the switch at the vendor is sure, and hx cannot turn it for you. Where it is off there is nothing to do.
- `hx` opens in the chat. Write a thought, not a finished goal: the keeper reads the project, asks, and writes down the goal, which you see beside the talk as it changes. Ctrl+G opens all of it. `/start` begins the work with the goal that you see, from the project as it is then. If you know already what you want, `/start` and your words begin at once.
- For a small change during the work, tell the keeper. For another goal type `/goal`: the workers stop, and you talk about it as at the beginning. What was measured stays, and so do the instruments and the dashboard. `/start` goes on, also when you changed nothing.
- The window has parts: Chat, Workers, Accounts, Settings. Tab goes to the next one, or press it with the mouse. The chat shows what the keeper says and does, and Ctrl+O shows all of it; beside it, or under it in a narrow window, are the workers and how much of each account is left.
- `Accounts` says which accounts hx may use, also during work. `r` gives one a name, such as "Claude work", and it is remembered when you remove the account and connect it again. `Keeper`, in the settings, says who the keeper is: the account, the model and the effort. Both count for every project.
- Ctrl+V puts an image that you copied among your words, and so does dropping an image file on the window. `@` and a few letters offer the files of the project.
- The work goes on without the window. The computer does not go to sleep by itself while something is at work or planned. `Stop` in the settings ends both.
- Under Settings, `Stop` ends all work at once, and `Let the work finish, then stop` starts nothing new and waits for what runs.
- Esc stops the keeper until you write again. Esc twice goes back to something you said, the goal too, and you say it in other words: the keeper forgets what came after it, and the workers and their work stay. Shift and Enter is a new line where the terminal can tell it from Enter, else Ctrl+J.
- The work also goes on when you log in again. For that, hx writes one file when you open it on an open goal: `~/Library/LaunchAgents/dev.swarmness.hx.plist` on a Mac, and on Linux `~/.config/systemd/user/dev.swarmness.hx.service` with a link to it in `default.target.wants/` beside it. It starts the goals that are open and not stopped, and nothing else. Delete the file, and the link, when you remove hx; while you use hx, it comes back the next time you open a goal. With `$HX_ROOT` set, hx writes no such file.

On Linux:

- Use hx as a user of your own and not as root: `claude` refuses to work without its questions as root.
- After a restart the work goes on once you log in. A logout can end it until then. With `loginctl enable-linger` it goes on without a login and after a logout: good for a server. Without systemd nothing starts by itself.
- In GNOME before version 50 you may not be able to send the computer to sleep while hx is at work. Stop the goal first.
- Over SSH there is no browser. hx says the address of the dashboard: `ssh -L PORT:localhost:PORT` brings it to you. ChatGPT is signed in with a code, which you may have to allow in its security settings first. What you mark in the window is copied by your terminal, if it can do that.

What the vendors' terms say about such use, and what they leave open, is in [docs/spec/terms.md](docs/spec/terms.md). The risk is yours.

## More

| | |
|---|---|
| [docs/spec/](docs/spec/README.md) | how it works |
| [docs/decisions.md](docs/decisions.md) | what was decided, and why |
| [AGENTS.md](AGENTS.md) | for whoever works on the code |
| [docs/FOUNDING_ISSUE.md](docs/FOUNDING_ISSUE.md), [docs/EVIDENCE.md](docs/EVIDENCE.md) | a record of the first design, a measuring service, which was dropped |

The code is under the [MIT license](LICENSE).
