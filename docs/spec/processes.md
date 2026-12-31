# Processes

`hx` runs as the owner, with no second user and no service of the system. The system only starts it again after a login. It runs on a Mac and on Linux.

| Process | What it does | Ends |
|---|---|---|
| `hx` | the window. It starts the parent when a goal is open and no engine runs | when the owner leaves |
| `hx _goal <home>` | the parent, in a session of its own: closing the terminal does not end it. It starts the engine again 10 s after one that broke | when the engine ends well |
| `hx _engine <home>` | the engine: the only writer of the goal's ledger. It passes about once a second and looks after the owner's requests, the keeper, the workers, the calls and the services ([keeper](keeper.md)). It keeps the computer [awake](#awake) while an agent, a call or a service runs, a task is open that an account can take now or later, or the keeper waits for a time or an account. A keeper that waits for [words of the owner](keeper.md#before-the-start) does not count. When only the owner can bring the keeper back, that is until they [have been told](#notifications). The service `page` alone does not count | when the goal is stopped or closed and nothing of it runs |
| `hx _login` | starts the parent of every goal that is open and not stopped. Where one runs already, the second ends by itself | at once |

- **The folder of hx** is `$HX_ROOT`, or `~/.hx`; only the owner can read it. `goals/<project>/<n>/` is the home of one goal (its ledger, `log/`, `STOP`, `FINISH`, `looked-at`, `owners-turn`), `work/<project>/<n>/` holds the folders of its agents, of which that of the keeper [stays for later goals](keeper.md#what-an-earlier-goal-left), `accounts/` the sign-ins, `tmp/` is the temporary folder of these processes. Nothing is made there when `hx` cannot open: on another system, no terminal, a program missing beside it.
- **After a login** the work goes on by itself. When the window opens on an open goal, or starts the parent of one, it writes a file, if that is missing or differs. The system then starts `hx _login` at each login, with the `PATH` and `LANG` that the window had: there are none at login, and the vendors' tools are found by them. A file that cannot be written stops nothing. With `$HX_ROOT` set there is no such file. hx calls neither `launchctl` nor `systemctl`, so the file counts from the next login.
  - **On a Mac** it is `~/Library/LaunchAgents/dev.swarmness.hx.plist`. `AbandonProcessGroup` is set, else macOS would end the parents together with `_login`, and `ProcessType` is `Interactive`, else it would limit the CPU and the disk of what they start: an instrument that measures a time would measure that.
  - **On Linux** it is `~/.config/systemd/user/dev.swarmness.hx.service`, and a link to it in `default.target.wants/` beside it. `KillMode=process` is set, else systemd would end the parents together with `_login`, and `TasksMax=infinity`, because all agents of all goals count as one service there. The program is started through `sh`: systemd takes none with a quote in its path. systemd starts it with the first login of the owner and ends all of it with the last logout, or, after `loginctl enable-linger`, with the computer. The same holds for what a window in a terminal of the desktop has started. Only what was started over SSH or on a text console stays after a logout, unless `KillUserProcesses` is set for the system. Without systemd nothing reads the file.
- **An update** can replace `hx` while it runs. What is started from then on is the new one. Linux names the running program `hx (deleted)` then, and hx looks for it without that.
- **`hx-ask-goal`** must stand in the same folder as `hx`.
- **No API key** goes to these processes: the window drops every such variable from their environment ([decisions](../decisions.md)).
- **One parent for each goal** (PROPOSED): it holds `log/parent.lock`. The window asks for one every 30 s while no engine runs, and an engine that fails at its start would otherwise gather parents.
- **Trouble.** When an engine breaks, the parent writes one sentence in `log/trouble`, which the window shows until an engine runs again. It is "Something broke: ... It is written in .../log/engine.log. I try again." The file goes when an engine has run for a minute or has ended well.

## Awake

The computer does not go to sleep by itself while there is work. A program holds the lock, and ends with the engine, however that ends. The lock is taken anew every 5 minutes (PROPOSED), before the old one goes: the desktop that gives it can come later than hx, or go and come back. The owner can still send the computer to sleep, but not in GNOME before 50 with systemd 257 or later: there its lock also stands in their way, until the goal is stopped or with `systemctl suspend -i`.

| System | Program |
|---|---|
| Mac | `caffeinate -i -w` |
| Linux | `systemd-inhibit --what=idle`, which systemd and KDE keep to, and `gnome-session-inhibit --inhibit suspend`, because GNOME looks only at its own. Another desktop may keep to neither. The lock `sleep` of systemd would hold for more of them, but it stands in the way of the owner everywhere, and over SSH it asks for a password |

## Notifications

The engine calls the owner with a notification of the system, with or without a window. The title is `hx: PROJECT`, and the text is one of these. No word of the owner, the keeper or an account is in it: it can show on a locked screen.

| When | Text |
|---|---|
| there is a reason to start a keeper, and for 15 minutes (PROPOSED) in which the computer was awake nobody could be it. One whose tool [only says that it tries again](tools.md#a-tool-that-gets-no-answer) counts as nobody. It is said once, and again only after there was a keeper, one that ended by itself or was at work for a minute (PROPOSED), or no reason to start one. Then the 15 minutes begin again too. So one failure and its rest of 10 minutes say nothing, and a keeper that fails at once each time is told of | "The keeper cannot go on. Open hx to see why." |
| the keeper said something with [`--needs-answer`](keeper.md#requests) | "The keeper needs an answer." |
| a version was given | "There is a result." |

Nothing else calls the owner: no other message, no worker that ends, no instrument.

- **At most one in a minute for a goal** (PROPOSED). What comes sooner waits, and of several only the one that stands first in the table is said. After a stop of the goal nothing waits any more, and after a restart of the engine the 15 minutes begin again.
- **Not while the owner looks at the window of this goal**, and what waited is then not said later. The window keeps a file `looked-at` in the home of the goal while its terminal says that it has the focus: it renews it every 2 s, and takes it away when the focus or the window goes. After 5 s (PROPOSED) it does not count any more. A terminal that does not report the focus counts as one where nobody looks.
- **The switch** is in the [settings](window.md#the-talk-and-the-other-parts), for every project: `notifications.json` in the folder of hx, `{"on": false}`. Without the file they are on. The engine reads it each time it has something to say.
- **The program** is `osascript` on a Mac, with the title and the text as arguments of its script and never in it, and `notify-send` on Linux. It is found in the same way as the vendors' tools, so the stand-ins of the tests count for it too. The engine does not wait for it, and when it is missing or fails nothing else happens.

Not tried: how it looks on a real screen, on either system. A Mac shows it under the name of the program for scripts, and may ask the owner once whether that one may show notifications. On Linux it needs a desktop that listens. Which terminals report the focus at the start, and not only when it changes, was not tried either.

## How the window reaches the engine

What the owner does in the window is a command: `stop`, `finish`, `resume`, `interrupt` (the keeper alone), or a decision, `say`, `start`, `goal` and `end`. Without an engine the window carries it out itself, under the lock `supervisor.lockfile`, which one engine or one such window holds at a time.

With an engine it writes a request, `control/outbox/<id>.json`, with `v`, `id`, `command` and, except for `stop`, `expires_at`: the moment when the owner stops waiting. The answer comes in `control/inbox/<id>.json`. Both are written aside and renamed, so that nobody reads half a file.

- The engine takes a request up by renaming it to `<id>.taken`, before it reads it. An unreadable one is answered as such.
- An owner without an answer in time takes the request back. If that succeeds nobody had taken it up, and nothing was recorded. If it fails, the window waits 5 s more and then says that the result is not known yet. For `start` that is 10 minutes (PROPOSED), because the project is copied meanwhile.
- A request past `expires_at` is answered as asked too long ago, and not carried out.
- A `.taken` file that is there when an engine starts is what the last one left. It is never carried out again: it is answered as not known, and removed.
- `start` carries the text of the goal that the owner saw, and what they say with it. It is recorded or refused with a reason, and never dropped.
- `goal` [opens the goal again](keeper.md#changing-the-goal), with what the owner says with it if they do. The answer comes before the agents have ended.
- `stop` first writes the file `STOP`, so it holds without an engine and whoever hears it. It is never taken back and never expires. Whoever deletes the file lets the goal go on.

### The slow stop

`finish` lets what is at work end by itself, starts nothing new, and then stops the goal as `stop` does. The engine writes the file `FINISH` in the home of the goal, so it also holds for the next engine, and removes it when the goal stops or goes on.

- **What ends by itself:** the workers and the keeper that are at work, and the calls. A worker can still start calls: it needs them to finish. The services stay until the goal stops. Nothing is cut off, however long it takes.
- **What waits until the owner goes on:** every open task, also one whose worker came to a limit or failed meanwhile, and one that the keeper gives out now. The keeper starts no call.
- **The keeper** is started only when the owner writes, and is told how it stands. What else happened is told after `resume`, as after any stop.
- `resume`, `/goal` and `stop` take its place. After a crash nothing is at work any more, so the goal stops at once, and so it does without an engine.
- An engine from before 2026-12-31 does not know it, and [says so](#how-the-window-reaches-the-engine).

**A read** never writes in the home of the goal. It opens the view read-only when that fits the events. While an engine runs the view may be behind for an instant, so the read tries again for 0.3 s. Else it makes a view of its own from the events, in a folder that is removed afterwards.

**Windows and engines of two versions** meet after an update: the engine that runs is the old one until the goal is stopped and goes on. So a request keeps its shape, and a field that is gone is still accepted. What only the new one knows waits for that: an engine from before images gives the keeper `[image 1]` without the folder. A draft is a new goal, so its engine is started from the new program. An hx from before 2026-12-30 that is started there anyway does not take it for a goal that has begun: it finds no version to copy, and starts no agent. It can also not start it. A request that the engine does not know, such as `goal` for one from before that, records nothing: the answer says that the goal still runs with hx from before the update, and that it knows this once the goal was stopped and goes on.
