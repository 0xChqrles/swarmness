# The keeper

A goal has one **keeper**: a model that talks with the owner, gives tasks to **workers**, builds instruments and hands over the result. It asks for what is to be on record, and the engine writes it. Its memory is its own file, `notes.md`. A worker gets the keeper's text as it is, and only the keeper is spoken to. What both are told at their start is in `keeper_prompt.rs`; it also asks both for honest words and numbers.

Before the work there can be [a talk](#before-the-start), in which the owner and the keeper work out the goal, and during the work the owner can [go back to it](#changing-the-goal).

There is nothing to approve, and hx has no opinion on how to split the work: a capable model gets that from plain words. Code is for what words cannot do: start agents, keep their work, and see the limits of the accounts.

## One pass

The engine does this about once a second:

1. It answers the requests of the live sessions.
2. It ends the records of sessions that are over: first the rest of their processes, then `version.kept`, `session.changed`, `task.changed`. A task is `ended` when its worker ended by itself. After a limit, a throttle, a sign-out, a failure, a loss, a silence or the owner's stop it is `open` again, and the next worker goes on in the same folder. After two failures in a row it is `ended` with the words of the tool. Only the keeper's `stop` makes it `stopped`, and the owner's [`/goal`](#changing-the-goal).
3. It looks at silence. A worker without output for 45 minutes wakes the keeper once (PROPOSED), and goes on: it holds up nobody. A line in which the tool [only says that it tries again](tools.md#a-tool-that-gets-no-answer) is no output. When nothing but such lines came for 15 minutes, from the first to the last of them, the keeper is woken then (PROPOSED). It is told again only after a new sign of life. A keeper that is silent for 2 hours is ended, also when it tries again all the time. A session that waits for a call is not silent. After a gap of more than 2 minutes between two passes the machine slept, and these times begin again. In the same lines it reads whether a session is billed, and it ends what would go [beyond the plan](accounts.md#paid-usage) of an account with paid usage.
4. It answers the programs of the calls, and writes the end of each call that is over ([calls](instruments.md#calls)).
5. It starts the keeper if there is a reason, then one worker, for the oldest open task that has an account ([accounts](accounts.md#which-account-serves)). One in each pass, because a start takes seconds and nobody is answered meanwhile.
6. It looks at the services: starts, starts again, ends, and answers them ([services](instruments.md#services)). This goes on when the goal is stopped or over, until none is left.

**What a session leaves behind** ends with it: its process group, and for a worker every program of this user that works inside the folder of the task and has no terminal. One with a terminal is the owner's, who looks around there. A stop does the same for the whole work folder of the goal. What an instrument started is not the session's: the calls and services are left alone. What works inside the `data/` of an instrument can belong to its service, so on a stop and at the end of the goal it is ended after the last service.

**On the owner's stop** sessions and calls end at once. Then the instruments in use end, each with its `stop`. The engine ends when nothing of all this runs.

**The folder of a task** goes when the task is over and what was in it is kept as a version. What git ignores and repositories inside it are not in a version and go with the folder; the worker is told so at its start. When keeping failed, the folder stays and the session says why. A task that [`/goal`](#changing-the-goal) stopped is different: the owner did not say that anything can go. Its folder stays as long as a call from before runs, and until the goal is over when it has something that is in no version. A folder is moved aside before it is removed, so that after a crash what is left of it is not taken for the work. When the goal is closed, the keeper's copy of the project goes too; its notes and its instruments stay.

A session has its folder `sessions/<id>/` with the prompt, the process group and the raw stream, `raw/stdout.jsonl`. When a session on a task was cut off, the next worker is told where that file is, for each session on the task before it: it can read what was done and tried. This works with every account and vendor.

**A worker waits in one command.** With each command a model reads all that it has seen so far once more, so one that looks every 30 seconds after a job on another computer pays for its whole session each time. It is asked to wait in one command that ends when the job is done or has failed, with the longest time that its tool allows. That is asked for in words, and nothing enforces it.

**After a crash** no session is taken over. A process group is ended if its leader has the start time that was noted. The work in its folder is kept as a version, the session ends as `lost`, and its task is open. A call without an end is ended as `cut off: hx broke off` and not started again. The services are ended and start again.

## Before the start

A goal can begin as a draft: the owner writes a thought, and the keeper finds out with them what they want. Only the owner starts the work, with [`/start`](window.md#start) in the window.

**The keeper of a draft talks.** It has a prompt of its own, and it is a short one: read the project, ask only what cannot be found out, few questions at once, with a proposal of its own, say what will not work. There is no table of rules: a capable model knows how to do this. Of the [requests](#requests) it has `look`, `say`, `wait` and `keeper`. The engine refuses the others and says why, so nothing can be built before the start. That it changes nothing outside its own folder is asked for in words. Nothing is copied yet: it reads the project in the owner's folder. To "go" in words it answers that `/start` does it.

**It stays in the conversation.** Each answer ends with `./ask wait owner`, so one session hears one message after the other and keeps in mind what it has read. While it waits no model is used, the session is not silent, and it does not keep the computer [awake](processes.md#awake). The file `owners-turn` in the home of the goal tells the window whose turn it is, and holds the id of the last message that the keeper has heard. When the tool has broken the wait off, which hx sees because that `./ask` is gone, it is not their turn until the next wait. When nobody has said anything for 30 minutes (PROPOSED) the wait answers so, and the keeper ends. A keeper that is at work on a started goal has no such wait: it would hear of nothing else meanwhile.

**Only the wait brings the owner's words**, and the answers to `say`, `look` and `keeper` do not: with `./ask say "..." && ./ask wait owner` in one command the keeper reads all of it at the end. What the wait has printed counts as heard (`seen`). Words that nobody has read do not count: the next wait brings them once more.

**A keeper that waits has dealt with all that it heard.** Whatever ends it then, a stop, a crash, a restart of the computer or its account, the next one starts when the owner writes and not before. So a keeper that waits is ended when another one was [picked](accounts.md), by the owner or with `./ask keeper`, or when its account was turned off: the next words go to the right one. One that is still thinking gives its answer first.

**The goal is a file**, `goal.md` in the folder of the keeper: what is wanted, what done looks like, what is out, what is open. The keeper writes it with its own tools, and the window shows it as it changes.

**The start.** The window sends the text of the goal that the owner sees, and exactly that goes on record as the goal, whatever is in the file by then. Without a `goal.md` it is the first words. Then:

- `t0` is made, so the work begins from the project as it is at the start and not as it was when the talk began. When it cannot be copied nothing has begun, and the owner hears why.
- The keeper that talked is ended, and the next one starts at once with the full prompt, because "the owner has started the goal". "The goal" there is the confirmed text, and the talk before the start is in the talk, with a line where the start was. The notes stay. `goal.md` stays too, and that line says that the goal in the prompt counts.
- A goal that was stopped goes on, and a keeper that the owner had stopped does not hold it up. When nobody can be the keeper now, or no engine runs, the start is on record and the next keeper begins with it.

## Changing the goal

The owner: "now we should need a way to redefine goal, it stops all workers but you can then redefine a goal without losing all the aquired mesures and maybe instruments".

After the start `/goal` makes the goal a draft again: the same one, with its home, its ledger and its talk. It is the talk of [Before the start](#before-the-start), and all that is said there holds here too. `/goal WORDS` says the words as well. Without words nobody is asked: it is the owner's turn. A small change needs none of this: the owner tells the keeper while the work goes on.

| | What becomes of it |
|---|---|
| the agents | they end, the keeper too, also in the middle of a request. The next one starts when the owner writes |
| the tasks that ran, were open or waited | they are `stopped`, and what is in their folders is kept as versions. None goes on by itself later. A folder with something that git ignores [stays](#one-pass), and the keeper is told where it is |
| the calls that run | they go on to their end, also those of a worker that was stopped, and their results are on record: a measurement can be slow, far away and scarce. hx starts each call at once, so none waits. A request that nobody had taken up yet is not carried out |
| the versions, the instruments in use with their services and data, `notes.md`, the images, the talk | they stay. A page is online at the same link |
| `goal.md` | it is the goal that was in force, from the first moment. What was in the file is gone |

- **The keeper of this talk** has `./ask stop c7` too, for a call that the owner does not want any more. It has a copy of the project with all versions.
- **Nothing but the owner's words starts it.** What ends or calls during the talk is told to the keeper after the start, also what the one that talked has read or stopped: it did none of the work.
- **What it is told.** In the talk stands where the owner stopped the work, what the goal was until then, and which calls were made for it, if there were any; this stays there. In the talk, and after the start until a keeper has ended by itself whose notes the owner has not taken back since, it also reads which tasks were stopped, each with its last version, that what was measured for another goal than the one now stays true and may not answer it, and that it should tell the owner which results still count and which instruments have to change. hx judges and deletes nothing.
- **`/start`** goes on from the versions that are there. `t0` stays what it was: nothing is copied again. The reason is "the owner has started the goal again". With an unchanged goal the keeper is told to go on where it stopped, so that is how the owner changes their mind.
- **A goal that was stopped** goes on with `/goal`, as with `/start`. In a draft and in a goal that is over it is refused with a reason.
- **After a crash** the next engine ends what is left to end. Only that the goal is open again has to be on record for that, and it comes first. The words come right after it.

## What the keeper is told of the talk

A keeper starts fresh each time, so its prompt has the goal and the talk. **The goal and what the owner said are always whole.** Of the keeper's own messages the last 10 are whole, up to 10,000 characters each: a Mac starts no program with a megabyte. The 50 before those are cut to their first 300 characters, with `…`: "yes, do that" needs what it answers. Older ones are left out, and one line says how many (all these numbers PROPOSED). A line of a long message is set in, so that it cannot be read as the next message.

When something is cut or left out, the whole talk is in `talk.md` in the keeper's folder, and the prompt says so. hx writes that file anew from the ledger at each start of a keeper, so what the owner [took back](#the-owner) is in neither place. When nothing is cut there is no such file.

**Files and images.** `@src/main.txt` in the owner's words is [a file of the project](window.md#names-of-files), and nothing is said about it. Where the owner's words name an image that [is there](records.md#the-images), one sentence after the talk says that `[image N]` is the file N in that folder, with its whole path. The same sentence stands under [what the owner wrote meanwhile](#what-the-owner-wrote-meanwhile). The keeper opens the file with its own tool ([which can](tools.md#images)), and gives a worker the path.

After the talk stands its last [status](#requests), if there is one and it was not said for [another goal](#changing-the-goal), with how long ago it said that. It is asked to keep it true whenever something important changes, and told that often only the first 90 characters or so are in sight.

## What an earlier goal left

The notes and the instruments of a keeper stay when its goal is closed. The keeper of a later goal of the same project is told where they are, `work/<project>/<n>/keeper`: that `notes.md` and `instruments/` are in it, that all of it may be out of date, also the `data/` of an instrument, that no service of it runs, and that it copies what is still useful and changes nothing there. **hx copies and starts nothing of it by itself.** The owner needs no setting: "start fresh" in the goal is enough, because the keeper reads the goal.

It is the newest earlier goal whose keeper left a note or an instrument. When there is none, nothing is said. It is said until a keeper of this goal has ended by itself and `notes.md` has something in it: from then on the notes know it. When the owner [goes back](#the-owner) the notes are older ones, and it is said again until the next keeper has ended by itself.

## What wakes the keeper

There is one keeper at a time. It is woken for what has happened since the start of its last session that ended by itself, and all reasons are in one line:

- the goal is new, or the owner [started](#before-the-start) it, or started it [again](#changing-the-goal), or wrote, or went back in the talk ([below](#the-owner));
- a task ended: `t3 ended`;
- a program of an instrument said `ask wake`: `queue says: TEXT` for a service, `c7 (queue) says: TEXT` for a call. When one source said it several times, its last text and `(and 12 before)`;
- a call ended: `c7 (bench, t3.2) ended: LINE`, `c8 (submit) failed, exit code 3: LINE`, `c9 (bench) was cut off: hx was stopped`. A call that somebody stopped is no reason, unless that was [in the talk](#changing-the-goal) about another goal;
- a worker is silent: `t3 has said nothing for a long time`, or `t3 has only been retrying for a long time: its tool gets no answer`;
- the time it asked for has come.

Of the calls and of the sources that spoke only the last 10 are named, then `and 40 more calls`. Calls that ended while their worker was at work are the first to be left out: the worker could read them itself. The end of a worker's call is no reason while the task of that worker runs: the worker reads it, with `wait` or `look`. When the task does not run any more, the keeper hears of it. `ask wake` is for the keeper, whoever started the program.

**What the keeper has read is not told again.** An answer to `look t3` shows the end of that task, what its worker put in use and all of its calls, an answer to `look c7` the end of that call and what it said with `ask wake`. When the keeper ends by itself, these are written with its session (`seen`), and the next one is not woken for them. This holds only for an answer that `./ask` has printed: it then deletes the file in `inbox/`, and an answer that is still there was read by nobody, for example because the tool had ended the command. The list of all, `look` alone, does not count: who looks for one line in it may miss the others. `wait c7` counts only when that call had already ended: a [later answer](#requests-that-take-long) may come when the tool has moved the command away and the keeper is about to end, so that end is told once more. Nothing of this counts after a session that was cut off, failed or was stopped, except [while it waited for the owner](#before-the-start), nor when the owner went back in the talk.

**What a worker put in use** is told with the next reason, `t3 put bench in use as o4`, and is no reason by itself: a worker that builds an instrument may do it many times. `look t3` shows it too, so whoever reads the end of the task knows of it.

If no task is open or running, no call runs, no time is waited for, and its last session gave no version, it is woken **once more** with "no task or call is open and nothing is planned". A service does not count here. That reason does not count twice in a row: then only the owner starts it. But when the keeper has read the end of a task or a call that came while it was at work, it has done something, and is woken with that reason again. An open task that names an account which only the owner can make usable again (it is signed out, not selected, or is gone), or one with [paid usage](accounts.md#paid-usage) whose tool gives no number, does not count as open here: the keeper can choose another one.

A session that is cut off has dealt with nothing: the next one gets the same reasons and messages, and "your last session was cut off", because its notes do not say what was done already. After the owner's own stop ([below](#the-owner)) it is "the owner stopped your last session". After a failure it reads who it was and the words of the tool: "your last session, as claude-2/NAME, failed: ...".

## Requests

A session has a program `./ask`. It writes `outbox/<id>.json` and waits for `inbox/<id>.json`; hx has 60 seconds to take the request. It ends with 0 for yes, 1 for no and 3 for no answer. The engine alone writes the ledger. What a request changes is on record, and the request itself is not. A file that cannot be read, is larger than 256 KB or is a link is deleted. Both sides take a request with a rename, never by deleting it: on APFS two programs can both be told that they deleted the same file, and a request would be withdrawn and carried out.

| Request | Who | What it does |
|---|---|---|
| `look [ID or NAME]` | all | the state in plain text; with an id all about a task (also what its worker put in use), a version, a call or a set; with a name all about an instrument: its files, its data, its service, its history and its last 50 calls. Of each session of a task it says the account, the model and the effort it was started with, [which model answered](tools.md#which-model-answered) if the tool said so, and where its raw stream is, and while its tool gets no answer "Retrying, try 54". Last words that were cut say so. With an account it says how much is left at this moment, "39 % left of 5 hours; 80 % left of the week" or "no 5-hour limit", and lists the models and efforts that its tool offers ([below](#requests-that-take-long)). Without an id: how much of each account was left when a session last began or ended on it and how many sessions of this goal work with it, "39 % left of 5 hours, resets 14:00; 3 at work", and beside its id [the name](accounts.md#numbers-and-names) that the owner gave it, `claude-2 "Claude work"`; the instruments, what runs, waits and has ended. Of the ended tasks and calls it shows the last 20 of each and how many there were before, and of a task the first 200 bytes of its worker's last words in one line |
| `task "..." [--from ID] [--model claude\|codex\|agy\|ACCOUNT[/NAME][@EFFORT]] [--no-instrument]` | keeper | opens a task. Without `--from` it starts from `t0`, and is refused as soon as there is another version. The answer says what the task waits for, if no account is open for it |
| `stop ID "why"` | keeper, in a [second talk](#changing-the-goal) only for a call; a worker only for its own calls | ends a task and keeps its work, or ends a call. Whoever waits for a call that somebody else stopped would not hear of it |
| `instrument NAME "what it is"` | keeper, worker | puts `instruments/NAME/` of the keeper's folder in use as it is now ([instruments](instruments.md#instruments)) |
| `instrument NAME --drop "why"` | keeper | takes it out of use. Its calls go on |
| `run [--version ID] [--stdin] NAME [ARG...]` | keeper, worker | starts a call and answers at once with its ID ([calls](instruments.md#calls)). What stands after the name goes to the program as it is. `--stdin` passes on what `./ask` reads there; it has to be said, because the standard input of an agent may never end |
| `wait c7` | keeper, worker | answers when that call has ended, with what `look c7` says. hx sets no time limit, but the tool around the command has one: `claude` ends or moves away a command after at most 10 minutes [V]. The agents are told to start the wait again then: the call goes on |
| `wait owner` | the keeper of a [draft](#before-the-start) | answers when the owner has written, with their words, or when nobody has for 30 minutes. The tool around it may end it too, and it is started again |
| `wake "..."` | a program of an instrument | wakes the keeper ([below](#what-wakes-the-keeper)). It prints nothing |
| `say [--needs-answer] "..."` | keeper | a message to the owner. With `--needs-answer` a [notification](processes.md#notifications) calls them too: for when the keeper cannot go on without them |
| `give ID "..."` | keeper | puts a version in the owner's project as a new branch, or as a folder beside it without git, and shows the words. A [notification](processes.md#notifications) calls the owner. It ends nothing, and can be asked again |
| `status "..."` | keeper | one line for the [owner's window](window.md#where-it-stands): where the goal stands, what comes next, and when, if that can be said. Line breaks become spaces. It has at most 200 characters (PROPOSED), and a longer one is refused. An empty text takes it away. hx keeps the last one and does not read it. It is no message and no part of the talk |
| `wait 12h` | keeper | the time of its next start, if nothing happens before |
| `keeper WHO[/NAME][@EFFORT]` | keeper | who the keeper is from its next session on: a vendor or an account, a model and an effort. It holds until something else is said, here or by the owner in the window ([accounts](accounts.md)). While it cannot be used [there is no keeper](accounts.md#which-account-serves). When a session failed as that one, it is tried again after its rest |

An ID may be written as the tag of the version too: `hx/t3.1`.

A program of an instrument has `look` and `wake`, and no more. A worker whose task was given out with `--no-instrument` has `look` alone: its prompt names no instrument, and `look` shows it none.

While hx holds a request, it stays in `outbox/` under its new name, `<id>.json.taken`. By this file `./ask` knows that the answer will come, however long it takes: a second try could start a call twice.

### Requests that take long

`wait c7` is answered when the call has ended. `look ACCOUNT` asks the tool of that account twice, without a model call: how much is left, which is noted for the account, and which models it has. Each may take 30 seconds. The answer also says whether the account has the [owner's connectors](accounts.md). A thread of its own does that, so the engine and every other request go on. A tool that does not answer, or answers without a number for the account, is said not to: "its tool did not say how much is left now: a number here is the last reading", "its tool did not say which models it has: ...". One who has ended meanwhile gets no answer. The engine does not wait for the tool when it ends: the tool sees its input closed and ends by itself. One that hangs for good would stay.

### What the owner wrote meanwhile

Every answer to the keeper ends with what the owner has written meanwhile. An answer that comes later, to `wait c7` or `look ACCOUNT`, may find nobody who reads it, so the next answer says it again. It is woken for that once more all the same, unlike for [what else it has read](#what-wakes-the-keeper): the owner is heard twice rather than not at all. In a draft it is [different](#before-the-start).

## The owner

The owner's decisions are written to the ledger, with or without an engine, and the loop acts on them: a message, and the end of the goal. The end is always `ended`: the owner started something new. After a version was given nothing happens until the owner writes, and then the same keeper goes on with its notes.

**Stopping it.** The owner can end the keeper's session and nothing else (`interrupt` of the control requests; it ends as `interrupted`). Then no reason of [What wakes the keeper](#what-wakes-the-keeper) starts a keeper before the owner has written. The workers, the calls and the open tasks go on.

**Going back.** The owner can put something they said in other words, or the goal. That is one `message.said` with `instead_of` ([records](records.md)): the talk goes on from there, and the next prompt has nothing of what was said after it. The keeper at work is ended, and `notes.md` and `notes/` are as they were at the start of the first keeper that heard those words: hx copies them to `sessions/<id>/notes/` at each start of a keeper. In a [draft](#before-the-start) one keeper hears many messages, so they are also copied before each of them, to `sessions/<id>/heard/<time>/`, and `goal.md` goes back with them. A message that no keeper has heard yet has changed nothing, and nothing is copied back. Nobody goes back to before the last `/start` or `/goal`: after a start the goal can be put in other words, and the talk that led to it stays, with the notes from it. Nothing else goes back: the workers and calls go on, and versions, instruments, images, the status and what was given stay. The keeper hears of it in its reasons, and can stop what no longer fits.

## A page for the owner

The owner wanted a page about the goal that the keeper builds and keeps, at a link that never changes. It is the service of the instrument named `page`, and hx says nothing about what a page is or who makes it. Two things differ by that name, and no more:

- the owner's window shows its address, or what is wrong with it ([window](window.md));
- it alone does not keep the computer awake.

Its port is the one of every service: picked once and kept in `goal.json`. If another program has it later, hx says so in the place of the link and does not move. The page can read the state of the goal with `ask look`. After a stop it is offline, and when the owner goes on it is back at the same link.
