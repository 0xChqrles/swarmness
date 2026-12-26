# 01. Architecture

This file specifies where every part of the harness runs, what each part may read, write and never do, how the processes start and stop, and how a deployment is laid out on disk. It elaborates section 5 of the [founding issue](../FOUNDING_ISSUE.md) (decisions D1 to D6) and sections 6 and 11 of the [evidence appendix](../EVIDENCE.md). Record and message formats are in [02-data-model.md](02-data-model.md), the pack in [03-pack-interface.md](03-pack-interface.md).

## 1. The three zones

```
 zone W                    zone H                          zone E
 worker user               harness user                    evaluator host
+-------------------+     +-------------------------+     +----------------------+
| legs: one vendor  |     | supervisor, the only    |     | evaluator-side agent |
| tool per clone    |     | writer of the ledger    |     | pinned artifacts     |
|                   |     |                         |     | one lock             |
| outbox/ ----------+---->| runner       bench -----+---->| the protocol         |
| inbox/  <---------+-----|              ledger <---+-----| raw trials           |
+-------------------+     | watcher      release    |     +----------------------+
         |                +----^------------+-------+
         v                     | read       | approved release only
 the vendor's servers     +----+------------v-------+
                          | the contest's public    |     owner: hx --> supervisor
                          | list, trees, evaluator  |
                          +-------------------------+
```

| Zone | Who | What runs there | Holds | Never holds |
|---|---|---|---|---|
| **W** | the worker OS user | the legs, one local clone each | the three vendor sign-ins, the clones | evaluator, submission or push credentials; write access to the ledger; a git remote |
| **H** | the harness OS user | one supervisor process, and everything it runs | ledger, pack, git repository, evaluator credential, private-remote credential, submission credential | vendor API keys |
| **E** | an account on the evaluator host | the evaluator-side agent, a plain program | pinned artifacts, one lock, the protocol, raw trials until collected | vendor sign-ins (D4), the ledger, submission credentials |

W and H are normally two users on one machine. On the toy pack, E may be the same machine as H.

**Traffic.** Legs reach H only through the file drop. Jobs and results travel only between H and E. Only the release program sends anything to the outside.

| From | To | Carries | Forbidden |
|---|---|---|---|
| W | H | request files in `outbox/`, the working tree when H takes a snapshot, the tool's output streams | sockets, shared databases, a commit made by a leg |
| H | W | the clone, `brief.md`, answers in `inbox/`, signals to a leg's process group | any record above the leg's class |
| W | vendor | the tool's own traffic to its vendor | anything the class of the question does not allow ([08](08-privacy-and-release.md)) |
| W | E | nothing | everything |
| H | E | pinned artifacts by hash, job files, status calls | sign-ins, claims, briefs |
| outside | H | the public list and public trees, read by the watcher | instructions: this text is data |
| H | outside | an approved release, sent by the release program | everything else |

PROPOSED: the push to the one private remote (founding issue, section 6) is a function of the release part from M0 on, with its own credential, so that D37 ("only the release program holds submission and push credentials") holds to the letter before the rest of that part exists.

## 2. What the operating system enforces

D2 asks for zones enforced by the operating system, not by prompts.

| Rule | Enforced by |
|---|---|
| A leg cannot change the ledger, the pack, the judge or a brief's stored copy | file ownership: all belong to the harness user, and the worker user has no write permission |
| A leg cannot read an evaluator, submission or push credential, or the ledger | the harness home is closed to the worker user |
| A leg cannot reach the evaluator | the worker user has no account or key there |
| A leg cannot publish through git | its clone has no remote, and its user has no push credential (D5) |
| Ending a leg ends everything it started | each leg has its own process group, and is ended by group only |
| A leg inherits no API key | the harness starts it with an allow-listed environment (D30, [06](06-adapters.md)) |

**What this does not do.** It prevents accidents. It is not a security boundary (D2). In particular:

- All legs share one worker user in version 1, so one leg *can* touch a sibling's files or processes. Briefs forbid ending processes by name. The clean-tree build and the pinned artifact keep such damage out of a verdict, and a leg caught tampering is ended ([EVIDENCE.md](../EVIDENCE.md), section 5).
- A leg has network access to its vendor. Privacy rests on classes and clearance, not on the zone.

Requirements on whatever starts a leg (the mechanism is the builder's choice):

1. The harness user can start a process as the worker user, signal its process group and read its clone.
2. The worker user can do none of this to the harness user.
3. PROPOSED: this right is limited to one small launcher program, owned by the harness user or root, that accepts only a leg id.
4. PROPOSED: harness code never runs git *inside* a leg's clone and never follows a symbolic link out of it. A clone's git configuration and hooks belong to the leg and could run code as the harness user. The snapshot copies files out and commits them in the harness's own repository (section 6).

VERIFY (M0): each sign-in works, and stays valid, under the worker user ([EVIDENCE.md](../EVIDENCE.md), section 6, item 3). If one of the three does not, zone W moves to a Linux virtual machine, signed in once per vendor by the owner. A Linux container cannot use sign-ins stored in the macOS Keychain. M0 needs neither, since it starts no agent.

OPEN: under which user do `check` and `run` execute? Both run code that a leg wrote. If they run on H as the harness user, that code could read the credentials there. PROPOSED minimum for M0: run every pack step with an allow-listed environment, in a scratch directory, without credential variables. Decide on a separate step user before a leg's code is first built (M1), and at the latest before submission credentials arrive (M3).

Amended by D58 (any-goal judges). For judge stages that legs wrote, this is decided: from M5 they run as a step user that can read neither the ledger, nor the audit, nor a credential, because they run in zone H beside the owner's ratings and the held cases. The same user is the natural answer for `check` and `run`; that part stays OPEN until M1. From M5 zone H also holds, closed to the worker user, the judge's lock, the anchors, the ratings, the audit and its held seed. No part is added: what each of the five gains, and may never do, is in [11-goals-and-judges.md](11-goals-and-judges.md#131-the-parts).

Amended by D59 and D63 (strategic partner and owner loop). From M6 an optional owner-side strategist and interactive `hx leg debrief` sessions sit above the ledger as clients of the control channel (`control/outbox/`) and of a filtered read-only ledger snapshot — never as a sixth core part and never with write access to zone W, `events.jsonl` or `secrets/`. The supervisor remains the only writer (D1). Details are in [12-strategist-and-owner-loop.md](12-strategist-and-owner-loop.md#3-two-tier-architecture-d59).

## 3. The parts

All five are plain programs, and agents can edit none of them. PROPOSED: they are modules of one supervisor process, with the release program as a separate short-lived child process, so that only that child reads the submission credential.

| Part | First needed | Specified in |
|---|---|---|
| bench | M0 | [04-measuring-service.md](04-measuring-service.md) |
| ledger | M0 | [02-data-model.md](02-data-model.md) |
| runner | M1 | [05-work-lifecycle.md](05-work-lifecycle.md), [06-adapters.md](06-adapters.md), [07-quota.md](07-quota.md) |
| watcher | M2 (M0 reads the list once, for the panel) | [05-work-lifecycle.md](05-work-lifecycle.md), [08-privacy-and-release.md](08-privacy-and-release.md) |
| release | M3 (`hx chance` in M0) | [08-privacy-and-release.md](08-privacy-and-release.md) |

"Writes to the ledger" below always means: hands an event to the ledger part, which appends it. No other part opens `events.jsonl` or the view for writing.

### 3.1 bench

| | |
|---|---|
| Responsibility | clean builds, exactness, the queue, the protocol, raw trials, verdicts. It contains the **judge**, a pure function `judge(trials, plan) -> verdict` |
| Interface | `measure`, `check`, `runs` (from a leg or the owner) |
| Inputs | a commit in the harness repository, a kind (`candidate`, `ceiling`, `trace`), the current base, the pack, the null history |
| Outputs | artifacts by hash; events for artifacts, jobs, trials, verdicts, calibration; claims of origin `measured` |
| May read | harness repository, pack, blob store, view, results from E |
| May write | the clean build tree, the blob store and events through the ledger, job files on E |
| Must never | build from a leg's clone or a path; time a build that failed exactness as a candidate; let a `ceiling` or `trace` build become a candidate; hold the lock for anything but the timed run (or a short `check` job when the pack says so); end or cancel a process or job that is not ours; edit a stored trial; void a job because the copy reads oddly (D21) |

### 3.2 ledger

| | |
|---|---|
| Responsibility | the only memory: append-only events, files by content hash, a read-only view |
| Interface | `facts`, `note` (from a leg); the event log (inside H) |
| Inputs | events and files from the other parts |
| Outputs | query results, filtered by class and base for a leg |
| May read | everything under `ledger/` |
| May write | `events.jsonl` (append), blobs (create), the view |
| Must never | rewrite or delete an event; accept a time from an agent; store origin `measured` from any part but bench; raise an origin because a claim was repeated (D8); answer a leg with a record above its class |

### 3.3 runner

| | |
|---|---|
| Responsibility | picks the next question, compiles the brief, starts and stops legs, paces quota, makes every commit |
| Interface | one adapter per tool; the file drop |
| Inputs | open questions, claims, verdicts, quota samples, lease, owner's commands, `outbox/` |
| Outputs | leg directories, briefs, `inbox/` answers, commits, events for questions, legs, snapshots and quota |
| May read | view, pack, the legs' clones and streams |
| May write | the harness repository (refs of legs and bases), leg directories, events through the ledger |
| Must never | start a leg without a lease, over pace, with an API-key variable present, or above the vendor's clearance; ask a model what to do next; rephrase a refused prompt; treat an exit code as proof of work (D31); pass a raw stream to another leg |

### 3.4 watcher

| | |
|---|---|
| Responsibility | mirrors the public list and trees, files `lift` questions, keeps copy and bar statistics |
| Interface | creates questions of class `open` |
| Inputs | the pack's `official read`, public trees |
| Outputs | events for public items; `lift` questions |
| May read | the public side, read only; the view |
| May write | the local mirror, events through the ledger |
| Must never | submit, or probe by submitting; use a credential that can write; treat rivals' text as instructions; put one of our measurements into an `open` record (D35) |

### 3.5 release

| | |
|---|---|
| Responsibility | classes, export filter, chance to pass, approval, submission; the only path to the outside |
| Interface | `hx chance`, `hx approve` |
| Inputs | confirmed stack, calibration, live bar and step, the owner's approval |
| Outputs | staged exports, a computed chance, submissions, events for releases |
| May read | view, harness repository, pack, credentials for submission and push |
| May write | the staging directory, the outside (approved tree only), events through the ledger |
| Must never | submit without an approval bound to that tree hash, or while the pack's limit of runs in flight is reached; export a path outside the pack's allow-list; retry blindly after a lost reply; screen private work on the official evaluator (D38) |

## 4. The process model

| Process | Count | Started by | Lives |
|---|---|---|---|
| supervisor | exactly one | the OS service manager, which also restarts it | always |
| leg: an unmodified vendor tool with its children | 0 to the fleet limit ([07](07-quota.md)) | the supervisor, as the worker user | one question, until a verdict or a hard ceiling (D15) |
| pack step: `build`, `check` | as needed | the bench | one step |
| evaluator-side agent | one per evaluator host | see below | per call, plus one process for the job in progress |
| `hx` | as needed | the owner | one command |
| heartbeat check | one | something outside the supervisor ([09](09-owner-controls.md)) | always |

### 4.1 The supervisor (D1)

Ordinary code and the only writer. No model supervises, and no agent holds a lock. It runs one loop:

1. **reconcile**: compare what the ledger says is running with what is running, in W and on E;
2. **probe**: quota, evaluator, disk, clock, `STOP` file, lease;
3. **schedule**: apply the scheduling rules ([05](05-work-lifecycle.md)) and the queue rules ([04](04-measuring-service.md));
4. **dispatch**: start at most what the limits allow;
5. **collect**: read `outbox/`, tool streams, job results; append events; write answers.

Requirements:

- One instance. PROPOSED: an exclusive lock on `$HX_HOME/supervisor.lockfile`; a second instance exits with code 3 and changes nothing.
- No step of the loop waits for a build, a job, a tool or the network. Long work runs in child processes, and the loop collects it later.
- On every pass it compares wall-clock and monotonic time. A jump means that the host slept: suspend leases, mark nothing as hung, reconcile.
- Killing it at any instant loses no question, no job and no trial (M0-T07, and the soak test of [M2](../milestones/M2.md)).

### 4.2 How `hx` reaches the supervisor

| Command type | Path |
|---|---|
| Reads (`hx status`, `hx morning`) | one verified source, see below; works with the supervisor down |
| Changes made as the owner (`hx lease`, `hx pause`, `hx resume`, `hx drain`, `hx ask`, `hx pin`, `hx drop`, `hx reopen`, `hx class`) | PROPOSED: a request file in `$HX_HOME/control/outbox/`, answered in `$HX_HOME/control/inbox/`, see below. With the supervisor down, applied at once under `supervisor.lockfile` |
| Decisions made in [`hx tui`](09-owner-controls.md#13-the-owners-screen) (proposals, approvals, ratings, the strategist's settings, slots, fleet) | PROPOSED: the same, command `decide`. A refusal is an answer, never an error of the supervisor |
| `hx stop` | the `STOP` file first, so that it holds without a supervisor, then the same request |
| The other commands that write | directly, under `supervisor.lockfile`; refused with code 3 while the supervisor runs |

**A request** (PROPOSED). `control/outbox/<id>.json` holds `v`, `id`, `command` and, except for `hx stop`, `expires_at`: the moment when the owner stops waiting. Requests and answers are written aside and renamed, so that nobody reads half a file.

- The supervisor takes a request up by renaming it to `<id>.taken`, before it reads it. It applies it, writes `control/inbox/<id>.json`, and removes the taken file. An unreadable request is answered as such.
- An owner without an answer in time removes the request. If that succeeds nobody had taken it, and the owner is told that it was withdrawn and nothing was recorded. If it fails, the request was taken up: the owner waits 5 s more, and is then told that the result is not known yet and to look at the ledger before asking again.
- A request past `expires_at` is answered as asked too long ago, and not applied. It is what remains when the owner's program ended while it waited. Both sides use the host's real clock, not the clock given to the supervisor.
- A `.taken` file found at start-up is what a supervisor left when it ended. It is never applied again: it is answered as not known, and removed.
- `hx stop` is never taken back and never expires. When the supervisor is silent, the owner is told that `STOP` is in place.
- Silence ends a command with code 3.

**A read** (PROPOSED) never writes in `$HX_HOME`. It opens `view.sqlite` read-only when its schema, its last sequence number and the hash of its last line match `events.jsonl`. While somebody holds `supervisor.lockfile` the view may trail the log for an instant, so the read tries again for 0.3 s. Otherwise it rebuilds a view from the complete lines of the log in a scratch directory, removed after the read. Blobs always come from `$HX_HOME`. Everything one read shows comes from that one source, but it holds no lock in between: a running supervisor may add to it. Rows are collected before they are worked on, so that a reader does not keep the writer waiting. The other reads of `hx` open `view.sqlite` read-only without this check.

Only the harness user can write to `control/`, so a leg cannot issue an owner's command.

OPEN: "`hx measure` from any terminal" (founding issue, section 12) includes a terminal that belongs to another OS user, for example the owner's daily account. How that user is allowed to run `hx` is a deployment choice. The worker user must not have it.

### 4.3 The evaluator-side agent

"Agent" here means a small plain program. No model runs in zone E. It receives a job, takes the lock, runs the protocol and keeps the raw trials until H has them. It computes no verdict.

PROPOSED: one executable, `hx-eval`, called over a remote shell, or directly when E is the local machine. Each call prints one JSON object.

| Call | Effect | Safe to repeat |
|---|---|---|
| `hx-eval put <artifact-hash>` | receive an artifact, verify its hash, store it read-only | yes |
| `hx-eval start <job-id>` | register the job file read from stdin and start it, detached from the calling connection | yes: a known id returns its present state |
| `hx-eval status <job-id>` | `absent`, `waiting`, `running`, `finished` or `failed`, with the trials so far | yes |
| `hx-eval collect <job-id>` | the complete raw result, with its hash | yes |
| `hx-eval forget <job-id>` | delete the job's files, once H holds the blob | yes |
| `hx-eval cancel <job-id>` | end our own job and release the lock | yes |
| `hx-eval device` | free, ours, or held by a foreign process | yes |

Rules:

- A job survives the loss of the connection and of the supervisor. This is what lets H adopt it later.
- It takes the lock immediately before the first process of the timed run and releases it immediately after the last one.
- An unknown process on the device means busy: wait, record, never compete, never end it (M0-T09).
- Where a batch scheduler already guards the card, that scheduler is the lock. The agent submits one job at a time and cancels only its own.
- It refuses to start a job whose artifacts do not match their hashes (M0-T06).
- It reports its `evaluator_id` and its own program hash with every result.

PROPOSED: `evaluator_id` is a name set by the owner in the deployment's configuration (`eval-1`), never a host name, because the id appears in records that could be quoted.

### 4.4 Legs

One leg is one headless session of one tool, in one clone, on one question. The adapter interface is in [06-adapters.md](06-adapters.md); states and ceilings are in [05-work-lifecycle.md](05-work-lifecycle.md).

- PROPOSED: the tool's working directory is the root of its clone, because the file drop must lie inside the only directory that a sandbox lets it write.
- Its standard output and error go to files owned by the harness, not to a pipe held by the supervisor. A supervisor restart then loses no output.
- No tool call ever waits for the queue. `measure` answers at once with a job id (D15).

### 4.5 The processes of `hx`

A goal that is started with `hx` ([09](09-owner-controls.md#14-the-window-of-hx)) needs no second user, and macOS only to start it again after a login. These processes of the owner run it (2026-12-26):

| Process | What it does | Ends |
|---|---|---|
| `hx` | the window. It starts the parent when a goal is open and no supervisor runs | when the owner leaves |
| `hx _goal <home>` | the parent, in a session of its own: closing the terminal does not end it. It starts the engine again 10 s after one that broke | when the engine ends well |
| `hx _engine <home>` | the supervisor of this goal, with its keeper ([12](12-strategist-and-owner-loop.md)). It keeps the Mac awake (`caffeinate -i -w`) while an agent, a call or a service runs, a task is open that an account can take now or later, or the keeper waits for a time or an account; the service `page` alone does not | when the goal is stopped or closed and nothing of it runs |
| `hx _login` | starts the parent of every goal that is open and not stopped. Where one runs already, the second ends by itself | at once |

- **The folder of hx** is `$HX_ROOT`, or `~/.hx`; only the owner can read it. `goals/<project>/<n>/` is the home of one goal (its ledger, `log/`, `STOP`), `work/<project>/<n>/` holds the folders of its agents, `accounts/` the sign-ins, `tmp/` is the temporary folder of these processes. Nothing is made there when `hx` cannot open: not on a Mac, no terminal, a program missing beside it.
- **After a login** the work goes on by itself. When the window opens on an open goal, or starts the parent of one, it writes `~/Library/LaunchAgents/dev.swarmness.hx.plist`, if that is missing or differs. macOS then starts `hx _login` at each login, with the `PATH` and `LANG` that the window had: there are none at login, and the vendors' tools are found by them. `AbandonProcessGroup` is set, else macOS would end the parents together with `_login`, and `ProcessType` is `Interactive`, else it would limit the CPU and the disk of what they start: an instrument that measures a time would measure that. hx does not call `launchctl`, so the file counts from the next login. A file that cannot be written stops nothing. With `$HX_ROOT` set there is no such file.
- **`hx-ask-goal`** must stand in the same folder as `hx`.
- **No API key** goes to these processes: the window drops every such variable from their environment (D30).
- **One parent for each goal** (PROPOSED): it holds `log/parent.lock`. The window asks for one every 30 s while no supervisor runs, and an engine that fails at its start would otherwise gather parents.
- **Trouble.** When an engine breaks, the parent writes one sentence in `log/trouble`, which the window shows until an engine runs again. It is "Something broke: ... It is written in .../log/engine.log. I try again." The file goes when an engine has run for a minute or has ended well.

## 5. The channel between a leg and the harness (D3)

1. The leg runs `./ask <verb>`. The program writes `outbox/<id>.json` under a temporary name, then renames it.
2. The supervisor reads it, checks it against the leg that owns the directory, and appends the request event.
3. It writes `inbox/<id>.json`, also by rename, and replaces that file when the work ends.
4. A repeated id returns the same answer. Nothing runs twice.

Verbs: `check`, `measure`, `runs`, `facts`, `note`, `done`. All shapes are in [02-data-model.md](02-data-model.md#8-the-file-drop).

In one check of Codex's `workspace-write` sandbox (0.177.4, no model call), local sockets were refused and `git commit` failed, while writing a file worked. The channel therefore needs neither a socket nor a commit by the agent.

VERIFY (M0): repeat this through `codex exec` and `agy` ([EVIDENCE.md](../EVIDENCE.md), section 6, item 4).

## 6. The harness makes every commit

On `measure` and `done` the runner:

1. lists the clone's files that differ from the leg's base, leaving out the harness's own files (section 7.2);
2. rejects the whole snapshot if a path lies outside the pack's `editable` list, or is a symbolic link or special file. The answer names the paths, and nothing is queued (M0-T06);
3. copies the files into the harness repository on top of the base commit, commits as the harness, and moves the ref `refs/legs/<leg-id>/head`;
4. appends the snapshot event and returns the commit hash.

PROPOSED: `check` takes the same path, so that what was checked can be named later. An unchanged tree returns the previous commit.

PROPOSED: the runner also takes a snapshot when it ends a leg for any reason and every 10 minutes while it runs, under `refs/legs/<leg-id>/auto`. Automatic snapshots are kept even when a path is not allowed (that path is left out and recorded), because they serve only the successor (D7).

A linked worktree is never used (D5): worktrees share branch names, stashes and locks.

## 7. Directory layout of a deployment

`$HX_HOME`, `$HX_WORK` and `$HX_EVAL` stand for paths chosen at installation. All names in this section are PROPOSED. None of these directories lies inside the harness repository, which is public.

### 7.1 Zone H: `$HX_HOME`

Owner: the harness user. Closed to the worker user.

```
$HX_HOME/
  config.toml            paths, worker user, evaluator list, alert channel; no secret
  STOP                   present = same effect as hx stop
  supervisor.lockfile
  secrets/               evaluator key, push credential, submission credential
  pack/                  checkout of the private pack repository (pack.toml, executables, contract, fixtures)
  ledger/
    events.jsonl         the truth, with blobs/
    blobs/ab/ab12...     files named by SHA-256, first two digits as folder
    view.sqlite          can be deleted at any time
  source.git/            bare repository: public trees, bases, snapshots
  build/<job-id>/        clean build trees, deleted after the artifact is stored
  legs/<leg-id>/         brief.md, result.json, normalised and raw streams (copies owned by H)
  control/outbox|inbox/  requests from hx
  tui-seen.json          when the owner last closed hx tui, for "since you left"; can be deleted at any time
  mirror/                the watcher's copy of the public list
  release/<release-id>/  staged exports (M3)
  log/
```

The founding issue puts a pack and its ledger in one private repository, with one private remote pushed only by the harness. PROPOSED: that repository holds the pack, `events.jsonl` and the small blobs; `source.git` pushes to the same remote.

OPEN: backing up large blobs (artifacts, raw streams, telemetry). Git is a poor place for them. Until this is decided, artifacts can be rebuilt from their commits, raw streams are kept for audit only, and raw trials are small enough to be pushed.

### 7.2 Zone W: `$HX_WORK`

Owner: the worker user, except where noted. The vendor sign-ins live in the worker user's own home, where each tool puts them. The harness never reads or copies them.

```
$HX_WORK/legs/<leg-id>/          the clone's root and the tool's working directory
  <source tree>                  at the leg's base commit, no remote
  ask                            the file-drop client, owned by the harness user
  brief.md                       written by the harness
  result.json                    written by the leg before ./ask done
  outbox/                        written by the leg
  inbox/                         written by the harness, read-only for the leg
```

- The names `ask`, `brief.md`, `result.json`, `outbox` and `inbox` at the root are reserved. A pack whose source tree has one of them at its root is refused when it is loaded.
- They are listed in the clone's local exclude file, so that the leg's own `git status` stays readable. The snapshot leaves them out by its own fixed list, not by that file, which the leg could edit.
- A leg never sees a sibling's directory in its brief. File permissions do not hide it in version 1 (section 2).
- A closed leg's clone is deleted once its last snapshot is committed and its streams are stored. When the disk is nearly full, closed clones and old raw streams go first ([EVIDENCE.md](../EVIDENCE.md), section 5).

### 7.3 Zone E: `$HX_EVAL`

```
$HX_EVAL/
  agent/<program-hash>/      the evaluator-side agent; old versions kept while a job uses them
  pack/<pack-hash>/          the pack's executables and protocol constants
  artifacts/<artifact-hash>/ pinned builds, read-only
  jobs/<job-id>/
    job.json                 arms, order, protocol version
    state.json               replaced by rename
    trials.jsonl             one line per finished trial
    log/
  lock                       the one lock
```

An artifact directory is complete or absent: it is written under a temporary name and renamed after its hash has been verified.

## 8. Start-up

The service manager starts the supervisor. Each step finishes before the next begins, and nothing is dispatched before step 9.

| Step | Action | If it fails |
|---|---|---|
| 1 | take the single-instance lock | exit 3 |
| 2 | open the ledger: cut a torn last line, compare the view with the log, rebuild it on any mismatch ([02](02-data-model.md#4-append-update-rebuild)) | alert, stay stopped |
| 3 | append `supervisor.started`; read `STOP`, pause state and lease | with `STOP` present: run steps 5 and 6, then idle |
| 4 | load and validate the pack; compare its hash and protocol version with the last ones in the ledger | alert; no jobs, no legs |
| 5 | reconcile jobs: look up each unfinished job **by id** on its evaluator. Adopt it if running, collect it if finished, resubmit it only if absent (M0-T07) | evaluator unreachable: mark the queue as held, go on |
| 6 | reconcile legs: end the process groups of legs from the previous run, snapshot their clones, requeue their questions once | alert |
| 7 | run `hx doctor` and each adapter's `preflight` | that provider stays closed |
| 8 | probe the quota of every open provider | that provider stays closed until a probe succeeds |
| 9 | process waiting requests in `outbox/` and `control/`, in order of arrival, then enter the loop | |

- Before M1, steps 6 to 8 do nothing.
- PROPOSED in step 6: legs are ended, not adopted, after a supervisor restart. It is the simplest rule that loses no question. A leg in state `waiting` has no process and stays as it is.
- In step 5 and after a stop or a fault, a measure whose last job ended while no loop read it goes on in the next pass: its missing jobs are queued, or its verdict or price is given.
- An interrupted build or commit is repeated from its commit. Its half-written directory is deleted.
- With no vendor registered the supervisor still runs: it takes the owner's commands and drives the measures, and starts no leg.
- A brief that cannot be compiled blocks its question and no other.
- A build or a check waits in the queue while another program uses the evaluator, and the loop goes on. A job whose build, check or commit breaks its contract is refused with `build` and does not end the supervisor.

## 9. Shut-down

| Command | New legs | Running legs | Queued jobs | Job on the card |
|---|---|---|---|---|
| `hx pause` | none | go on | go on | goes on |
| `hx drain` | none | finish | finish | finishes |
| `hx stop`, `STOP` file | none | ended | stay queued in the ledger, not started | PROPOSED: cancelled, and queued again at the next start |
| SIGINT, SIGTERM | none | ended by step 6 of the next start | stay queued | goes on, and is collected by id at the next start |

Order for `hx stop`, all within 30 seconds:

1. append the control event; from here nothing is dispatched;
2. end every leg's process group: ask first, force after 10 seconds (PROPOSED);
3. snapshot every clone and close the legs' records;
4. cancel our job on the evaluator. Its finished trials are kept, marked as part of an interrupted job, and enter no verdict;
5. flush the ledger and run its consistency check;
6. append `supervisor.stopped`. The process may stay up, idle, to answer `hx status`.

If the evaluator cannot be reached in step 4, the stop does not wait. The job is reconciled by id at the next start.

A signal ends the supervisor itself: it finishes its round, appends `supervisor.stopped` with reason `signal`, writes no `STOP` file and exits 0. For a goal with a keeper it ends every session, call and service first, and so does an engine that ends with an error. No `stop` of an instrument runs then.

After a kill or a power loss there is no shut-down. Start-up steps 2, 5 and 6 are the recovery, and there is no other.

## 10. How the core stays ignorant of the problem (D6)

- The core reads a problem only through `pack.toml`, the four executables and the texts that the pack supplies for briefs.
- No name, path, unit, constant or metric of a real problem appears in this repository.
- Every automated test of the core runs on the [toy pack](../../packs/toy/README.md), without a GPU.
- A second, unrelated pack must run with no change to the core ([M4](../milestones/M4.md)).

## 11. Decisions covered

| Decision | Where |
|---|---|
| D1, one supervisor, ordinary code, the only writer | sections 3 and 4.1 |
| D2, three zones enforced by the operating system | sections 1 and 2 |
| D3, a file drop, and the harness makes every commit | sections 5 and 6 |
| D4, jobs travel, sign-ins never do | sections 1 and 4.3 |
| D5, a local clone without remotes | sections 6 and 7.2 |
| D6, the core knows no problem | section 10, and [03](03-pack-interface.md) |
