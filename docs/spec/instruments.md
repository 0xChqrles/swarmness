# Versions and instruments

The owner opens a folder, says what they want, and never writes a configuration. hx keeps the versions of the project, and starts the programs that the keeper built to help with the work. The records are in [records](records.md).

## Versions

The home of a goal is `goals/<name of the project>-<8 hex>/<n>/` under hx's root. The 8 hex digits are the start of the SHA-256 of the project's real path. A project has one open goal at most. A home is built under another name and renamed, so it is there whole or not at all, and of two starts at once one wins.

`versions.git` in the home holds each version with its files. It has the tag `hx/<id>` for every version: `hx/t0` for the start, `hx/t3.2` for the second version of task `t3`. It is made once, at the first start: when the owner [changes the goal](keeper.md#changing-the-goal) and starts again, `t0` and all others stay.

- **A worker hands in nothing**: hx keeps what is in its folder. The basic primitives are folders and programs, and a form to fill in is not one of them.
- **The project is only read.** hx writes to it only when the keeper gives a version: a new branch `hx/<the first five words of the goal>`, or a new folder beside it when it has no git, each with a number when the name is taken. The branch that is checked out, the index and the files stay as they are.
- **A start is the last commit.** What is not in it is named (`left_out` of `t0`): changed and new files, repositories inside the project, and files that git keeps as pointers. Without git, or without a commit, the start is the files that are there. A folder that is part of a repository's last commit means the whole repository. The home folder of the owner, a folder above it, and hx's own root are refused.
- **What a version holds** is everything in the folder but what the project's own `.gitignore` names. The owner's ignore file for all projects does not count: it could drop a folder that the project needs. What is left out is named with the version (`left_out`, at most 100 names).
- **The owner's list of commits** says what was done: the first line of the message is that of the worker's last words, or of its task when it said nothing, cut to 70 characters. `Version t3.2` stands below.
- **A repository inside the project** stays the name that the start had, and a new one is left out. hx never lets git look into one: its settings can name programs, and an agent can write them.
- hx starts git without the owner's settings, without hooks, and without any `GIT_*` variable. Nor does git fetch an object that is missing: the settings of a project can name a program for that. The filters of the owner's project do run when hx looks at what is not in its last commit, as with any `git status` there: without them git would name files that did not change. When it asks [what a version changed](window.md#a-result), no program that a setting or an attribute names is started to show a file.

## Instruments

An instrument is a folder `instruments/NAME/` in the keeper's folder. There are as many as the keeper wants, or none. What one is for is not the business of hx: it can measure versions, share out something scarce, watch something far away, or be a text. hx starts a program, keeps one alive, and wakes someone. **It tests nothing and asks nobody.**

| In the folder | What hx does with it |
|---|---|
| `run` | starts it when the keeper or a worker asks, with any arguments, as many at once as they like. Each start is a **call**, `c7` |
| `serve` | keeps it running while the instrument is in use. This is its **service** |
| `stop` | starts it before the instrument ends for good ([below](#services)) |
| `data/` | makes it if it is missing, and never copies, empties or deletes it. It is the instrument's own, and all its sets share it |
| anything else | nothing. A `README.md` that says how to use it is a habit that the keeper's prompt names |

NAME has letters, digits, `-` and `_`, does not begin with `-`, and does not look like an ID such as `t3` or `c7`.

**Putting it in use** copies the folder, without `data/`, to `instruments/<o3>/` in the home of the goal. This is the set `o3`. So what runs is what was put in use, while the work on the folder goes on. A link is copied as a link, wherever it leads. The newest set of a name counts, and the others are the history. A worker can do it too, because the keeper may have one build or repair an instrument; the set then says for which task, `look` shows it, and the keeper [hears of it](keeper.md#what-wakes-the-keeper). Only the keeper can take one out of use. Calls that run go on with the set they began with. A running service ends, without `stop`, and starts again from the new set.

## What a program gets

It runs as the owner, with everything the owner's user can, as every agent ([full access](tools.md#full-access)), in a process group of its own. Its environment has the owner's `HOME`, `USER`, `LANG` and `PATH`, with the usual places for programs added, and this:

| | For | |
|---|---|---|
| `$HX_DATA` | all | the whole path of `data/` |
| `$HX_CALL` | `run` | `calls/c7` in the home of the goal, a folder for this one call. It stays, and the last part of its path is the ID |
| `$HX_VERSION` | `run` with a version | the ID of that version |
| `CLAUDE_CODE_DISABLE_FAST_MODE=1` | all | one that starts `claude` is not [billed apart from the plan](tools.md#the-limits-and-paid-usage) |
| `$PORT` | `serve` | a port of this computer, picked once for each name and written in `goal.json` (`ports`) |
| `ask` | all | a command, first on the `PATH`: `ask look [ID or NAME]` and `ask wake "..."`, nothing else ([requests](keeper.md#requests)) |
| working folder | all | for `run` the copy of the version, else `$HX_CALL`; for `serve` and `stop` `$HX_DATA` |
| standard input | all | for `run` what `--stdin` passed on, else nothing |

What hx keeps of a call is in `$HX_CALL/.hx/`: `out`, `err`, `in`, `pid.json`, and the box of its `ask`. That of a service is in `services/NAME/`, with its errors in `out` too, and that of its `stop` in `services/NAME/stop/`. When an output takes more than 64 MB of the disk, only its end is kept. The `pid.json` of a service and of its `stop` goes when they have ended: their number can be somebody else's from then on.

## Calls

`./ask run [--version ID] [--stdin] NAME [ARG...]` starts a call and answers at once with its ID. There is no limit on how many run, nor on how long one takes.

- **With `--version`** it starts in a plain copy of that version, which goes when the call ends. `t3` is the last version of that task. For a worker, `.` is its folder as it is now, kept as a version first.
- **Its result** is one line: the last that it printed, or, when it failed, the last on standard error if there is one. hx shows it and does not read it. `./ask look c7` shows the last 4 KB.
- **When the program exits**, what is left of its process group is ended, the end is written, and who waits for it is answered. A call goes on when the worker that asked for it ends.

| `end` | When |
|---|---|
| `ended` | exit code 0 |
| `failed, exit code 3`, `failed, signal 9`, `failed, it could not be started: ...` | any other end. No exit code means more to hx than this |
| `stopped: WHY` | the keeper stopped it, or the worker that had called it |
| `cut off: hx was stopped`, `cut off: hx broke off` | hx went away while it ran |

**hx never starts a call a second time**: that could do a thing in the world twice. After a stop or a crash what is left of its processes is ended, the call gets its end, and the keeper hears of it and decides. What a program needs to go on later, it can keep in `$HX_DATA`.

With less than 1 GB free on the disk no call and no service is started.

## Services

- A service that ends is started again after 10 seconds. After a crash of hx, and when the owner goes on after a stop, it is started again too.
- Its address is `http://localhost:$PORT`. When another program answers there, the service cannot start, or it has ended with another exit code than 0, `services/NAME/trouble` says so in one sentence until it is started again, and after an error until it has then run for 10 seconds: one that breaks at every start stays down. The [window](window.md#what-is-watched) says that it is down then, and `./ask look NAME` shows the sentence. One that ends well is not down: it may only have to look now and then.
- What it prints wakes nobody. `./ask look NAME` shows the end of it.
- **It ends for good** when the instrument is dropped, when the owner stops the goal, and when the goal is over. Then hx starts the program `stop` and waits for its end, at most 2 minutes, before it ends the service. An instrument with a `stop` and no `serve` gets this too. Everything else goes on meanwhile. When the instrument comes back in use before that is over, the ending is finished first.
- When the engine is ended by a signal or breaks, services are ended without `stop`.

The owner sees the names of the services in the chat, and every set in the settings ([window](window.md#the-talk-and-the-other-parts)). The service named `page` is the owner's ([keeper](keeper.md#a-page-for-the-owner)).

## What this does not hold

- A version that is run for a call runs as the owner. It can write to the whole computer, hx's records included, and it has the network.
- A version that finds out how an instrument measures can print what it wants to see. That is for the keeper to think of when it builds one.
- `stop` is no promise. It does not run after a crash, nor when hx is started again while the goal is stopped: something far away that costs money can stay on.
