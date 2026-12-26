# Processes

`hx` runs as the owner, with no second user and no service of the system. macOS only starts it again after a login.

| Process | What it does | Ends |
|---|---|---|
| `hx` | the window. It starts the parent when a goal is open and no engine runs | when the owner leaves |
| `hx _goal <home>` | the parent, in a session of its own: closing the terminal does not end it. It starts the engine again 10 s after one that broke | when the engine ends well |
| `hx _engine <home>` | the engine: the only writer of the goal's ledger. It passes about once a second and looks after the owner's requests, the keeper, the workers, the calls and the services ([keeper](keeper.md)). It keeps the Mac awake (`caffeinate -i -w`) while an agent, a call or a service runs, a task is open that an account can take now or later, or the keeper waits for a time or an account; the service `page` alone does not | when the goal is stopped or closed and nothing of it runs |
| `hx _login` | starts the parent of every goal that is open and not stopped. Where one runs already, the second ends by itself | at once |

- **The folder of hx** is `$HX_ROOT`, or `~/.hx`; only the owner can read it. `goals/<project>/<n>/` is the home of one goal (its ledger, `log/`, `STOP`), `work/<project>/<n>/` holds the folders of its agents, `accounts/` the sign-ins, `tmp/` is the temporary folder of these processes. Nothing is made there when `hx` cannot open: not on a Mac, no terminal, a program missing beside it.
- **After a login** the work goes on by itself. When the window opens on an open goal, or starts the parent of one, it writes `~/Library/LaunchAgents/dev.swarmness.hx.plist`, if that is missing or differs. macOS then starts `hx _login` at each login, with the `PATH` and `LANG` that the window had: there are none at login, and the vendors' tools are found by them. `AbandonProcessGroup` is set, else macOS would end the parents together with `_login`, and `ProcessType` is `Interactive`, else it would limit the CPU and the disk of what they start: an instrument that measures a time would measure that. hx does not call `launchctl`, so the file counts from the next login. A file that cannot be written stops nothing. With `$HX_ROOT` set there is no such file.
- **`hx-ask-goal`** must stand in the same folder as `hx`.
- **No API key** goes to these processes: the window drops every such variable from their environment ([decisions](../decisions.md)).
- **One parent for each goal** (PROPOSED): it holds `log/parent.lock`. The window asks for one every 30 s while no engine runs, and an engine that fails at its start would otherwise gather parents.
- **Trouble.** When an engine breaks, the parent writes one sentence in `log/trouble`, which the window shows until an engine runs again. It is "Something broke: ... It is written in .../log/engine.log. I try again." The file goes when an engine has run for a minute or has ended well.

## How the window reaches the engine

What the owner does in the window is a command: `stop`, `resume`, `interrupt` (the keeper alone), or a decision, `say` and `end`. Without an engine the window carries it out itself, under the lock `supervisor.lockfile`, which one engine or one such window holds at a time.

With an engine it writes a request, `control/outbox/<id>.json`, with `v`, `id`, `command` and, except for `stop`, `expires_at`: the moment when the owner stops waiting. The answer comes in `control/inbox/<id>.json`. Both are written aside and renamed, so that nobody reads half a file.

- The engine takes a request up by renaming it to `<id>.taken`, before it reads it. An unreadable one is answered as such.
- An owner without an answer in time takes the request back. If that succeeds nobody had taken it up, and nothing was recorded. If it fails, the window waits 5 s more and then says that the result is not known yet.
- A request past `expires_at` is answered as asked too long ago, and not carried out.
- A `.taken` file that is there when an engine starts is what the last one left. It is never carried out again: it is answered as not known, and removed.
- `stop` first writes the file `STOP`, so it holds without an engine and whoever hears it. It is never taken back and never expires. Whoever deletes the file lets the goal go on.

**A read** never writes in the home of the goal. It opens the view read-only when that fits the events. While an engine runs the view may be behind for an instant, so the read tries again for 0.3 s. Else it makes a view of its own from the events, in a folder that is removed afterwards.

**Windows and engines of two versions** meet after an update: the engine that runs is the old one until the goal is stopped and goes on. So a request keeps its shape, and a field that is gone is still accepted.
