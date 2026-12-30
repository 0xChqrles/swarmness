# Records

Every goal has a home with one ledger. This file says how the ledger works and what stands in it. The records say only what was said, what was asked for, what was kept, who ran, which instruments are in use and how their calls ended. hx keeps what an instrument prints and does not read it ([instruments](instruments.md)).

## The ledger

| In `ledger/` | What it is |
|---|---|
| `events.jsonl` | one event per line, only ever added to. **It is the truth** |
| `blobs/` | files named by the SHA-256 of their content, read-only |
| `view.sqlite` | tables made from the events. It may be deleted at any time |

```json
{"v":1,"seq":42,"ts":"2027-01-10T21:14:03.120417Z","type":"task.changed","by":"runner","data":{"id":"t3","state":"open","text":"Write the export.","from":"t0"}}
```

`seq` counts 1, 2, 3 without gaps. `ts` is stamped by the ledger, to the microsecond since 2026-12-27 and to the millisecond before: the window puts what was said and done in order by it, and an agent's own word for a time is never stored as one. `by` is `supervisor`, `runner` or `owner`: the engine, its keeper loop, and the owner.

**First the event, then the view.** An event that the view cannot take is refused before it is written. When the ledger is opened:

| Found | What happens |
|---|---|
| the last line was cut off | it is moved to `ledger/torn/`, cut from the file, and `ledger.repaired` says so. Its change never happened |
| an earlier line is broken, or `seq` has a gap or a repeat | the ledger does not open. Nothing is repaired by guessing |
| the view is behind, ahead, broken, or of another version | it is brought up to date or made again |
| a file in `blobs/` is missing or was changed | it is not used, and the check of the whole ledger fails |

**Events of the first version.** Goals that were started before 2026-12-27 also hold events that hx does not write any more, such as `pack.loaded`. They stay in the file, and the view leaves them out. An hx from before `status.said` does the same with that one: it opens the goal and shows no status.

## The goal

| Type | Fields | By |
|---|---|---|
| `charter.recorded` | `id` (always `g1`), `state` (`draft`), `charter`: a file in `blobs/` with the owner's first words | owner |
| `charter.changed` | `id`, `state`: `active` at the start, `draft` when the owner [opens the goal again](keeper.md#changing-the-goal), `ended` when they start something new. With the start of a [draft](keeper.md#before-the-start) `charter` too: the goal as the owner saw it; and with `draft`: the goal that was in force | owner |
| `control.changed` | `control` (`stop`), `active`: the owner stopped the goal, or lets it go on | owner |
| `supervisor.started`, `supervisor.stopped`, `ledger.repaired` | the runs of the engine, and what was repaired | supervisor |

**A draft** is a goal without a start on record, or one that was opened again after its last start. It is open like any other: a project has one at most, it is there again when the window opens, and the owner can end it. Its first words are also the message `n1`, so that they can be taken back like the others. Before its first start it has no `t0`: that is recorded right before it, and once. A goal that began without a talk, as all did before 2026-12-30, has its start right after its first words, and no message before it.

## The images

What the owner [put among their words](window.md#images) is in the home of the goal as `images/N.EXT`, and the text on record has `[image N]` in its place. There is no field for it: the number leads to the file. The window writes the file before it sends the words, and takes it back when it knows that they did not arrive; the first ones are made together with the goal. The numbers go on through the goal. An image keeps the one that it had in the field, unless another window has taken that meanwhile: then it gets the next one, in the text too. No image is deleted when the owner goes back in the talk.

## IDs

| Form | Record | Form | Record |
|---|---|---|---|
| `t3` | task | `n4` | message |
| `t3.2` | the second version kept of task `t3` | `w7` | session |
| `t0` | the first version: the project as it was at the start of the work. No task made it | `o3` | a set: one time that an instrument was put in use, or dropped |
| `c7` | a call: one start of the `run` of an instrument | `k1` | a wake: a program of an instrument asked for the keeper |

These ids count for themselves. An id has one spelling only (`t3.2`, never `t03.2`), because it becomes the name of a folder and of a git tag. An instrument has a name, and none that looks like an id.

## Events of the keeper loop

| Type | Required | Optional | By |
|---|---|---|---|
| `message.said` | `id`, `who` (`owner`, `keeper`), `text` | `result` (a version that was given to the owner), and with it `branch` or `folder`: where it is; for `who: owner` `instead_of`: the owner went back, and this stands in place of their message with this id, or of the goal (`g1`). What was said after that one is then not part of the talk any more; the records stay | owner for `who: owner`, else runner |
| `task.changed` | `id`, `state` (`open`, `running`, `ended`, `stopped`), `text`, `from` (a version) | `model`, `no_instrument`, `said` (the worker's last words, at most 4096 bytes; when they were longer the end of it says that they are cut), `why` | runner |
| `version.kept` | `id`, `task`, `commit`, `left_out` (paths) | `from` (absent for `t0`) | runner |
| `session.changed` | `id`, `role` (`keeper`, `worker`), `account`, `tool_version`, `state` (`started`, `ended`) | `task`, `model` (as it was named), `effort` (what the tool was given; an hx from before 2026-12-27 gave none when nobody named one), `is_usual_effort` (nobody named that effort), `answered` (the model that answered, when the tool said it), `in_place_of` (the one that should have, when `answered` is another), `why` (what woke the keeper), `end` (`ended`, `limit`, `throttle`, `signed_out`, `failed`, `silent`, `stopped`, `interrupted` (the owner stopped the keeper alone), `lost`), `words` (the tool's own error), `wake_at`, `next_keeper` (who the keeper is from its next session on, in its own words: `claude-2/NAME@high`), `named_at` (when that was said), `seen` (ids of tasks, calls and wakes, and in a [draft](keeper.md#before-the-start) of messages: what a keeper that ended by itself, or while it waited for the owner, [had read](keeper.md#what-wakes-the-keeper)) | runner |
| `instrument.set` | `id`, `name`, `state` (`in_use`, `dropped`), `text` (what it is, or why it is out of use) | `task` (whose worker did it; without one the keeper did, or it is from before 2026-12-27) | runner |
| `call.changed` | `id`, `instrument` (its name), `set`, `args` (at most 200 characters) | `task` (whose worker called it; without one the keeper did), `version`, `line`, `end` | runner |
| `keeper.woken` | `id`, `instrument`, `text` (at most 200 characters) | `call` (without one the service said it) | runner |
| `status.said` | `text` (at most 200 characters): where the goal stands. An empty one takes it away, and so does a start with another goal: no event says that, it is left out when it is read. It has no `id`, because only the last one counts | | runner |

A call without `end` runs. `end` is `ended`, or begins with `failed`, `stopped: ` or `cut off: ` ([calls](instruments.md#calls)). `line` is the last line that it printed, or of its errors when it failed, at most 200 characters. What it printed is in its folder and never in the ledger.

```json
{"type":"message.said","by":"runner","data":{"id":"n4","who":"keeper","text":"The export works.","result":"t3.2","branch":"hx/csv-export"}}
{"type":"task.changed","by":"runner","data":{"id":"t3","state":"open","text":"Write the export.","from":"t0","model":"claude"}}
{"type":"version.kept","by":"runner","data":{"id":"t3.2","task":"t3","from":"t0","commit":"4a4a","left_out":["node_modules/"]}}
{"type":"session.changed","by":"runner","data":{"id":"w7","role":"worker","task":"t3","account":"claude-1","tool_version":"<version>","state":"ended","end":"limit","words":"<the tool's words>"}}
{"type":"instrument.set","by":"runner","data":{"id":"o3","name":"bench","state":"in_use","text":"Counts the checks that pass."}}
{"type":"call.changed","by":"runner","data":{"id":"c7","instrument":"bench","set":"o3","task":"t3","version":"t3.2","args":"--fast","line":"41 of 44 checks pass","end":"ended"}}
{"type":"keeper.woken","by":"runner","data":{"id":"k1","instrument":"queue","text":"the machine is free"}}
{"type":"status.said","by":"runner","data":{"text":"41 of 44 checks pass. The dates are next, by about 18:00."}}
```

- Every event carries all its required fields, so each can be read alone. An optional field that is absent keeps its value; `null` clears it.
- An event with `at`, `started_at` or `ended_at` among its own fields is refused: the ledger stamps them.
- An account is named by hx's own id (`claude-1`), never by the name it has at the vendor or [from the owner](accounts.md#numbers-and-names). The id can be used again after a removal: in an old record it says which number that was, and not who.
- A text stays in the event, however long it is: it is the owner's or the keeper's own words, and the window reads them all.

## The view

A record is one row of `state` with the key `keeper:<type>:<id>`, for example `keeper:task.changed:t3`: the fields of each event laid over the row that is there, plus `at`, the time of the last event. A session and a call have `started_at`, from their first event, and `ended_at` too. The last `status.said` is the row `status`, and the last start of the goal the row `start`: a view from before 2026-12-30 has none, and its goals have no talk before it. Each time that the goal was opened again is a row `turn:<time>`, and so is each start before that.

**No version is the best one.** hx does not know what a result means, so it compares none. The history of the instruments is the list of their sets, and the newest set of a name counts; the files of each are in `instruments/<id>/`.
