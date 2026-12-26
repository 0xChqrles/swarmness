# The window

`hx` opens one window on one goal in the current project. Until there is a goal it asks one question at a time. From the first message on it has parts, on the word of the owner: "once you send the keeper first prompt you enter the real UI, you have all the tabs available to see the settings, the usage on the right or somewhere else whatever, the workers too on a sidebar, the dashboard pinned somewhere too".

**What it may do.** The owner says something, stops and goes on, connects and selects accounts, picks the keeper, starts something new, or leaves. There is nothing to approve: the owner said "I'm not approving anything, the keeper is me basically, I trust him, and if I want to be more involved I ask him to delegate me more decisions". What is said and the end of a goal go to the engine, or under its lock when none runs, as an event with `by: owner` ([processes](processes.md#how-the-window-reaches-the-engine)). The window starts the engine of an open goal when none runs, unless the goal is stopped. Closing the window changes nothing. After a login the work goes on without it ([processes](processes.md)).

## Rules

- **Looking never writes.** Moving, scrolling and changing parts add nothing to the ledger.
- **Paste is text.** It goes into the field. It is never a command and never sends anything.
- **Text from the ledger or a tool** loses its control characters before it reaches the terminal.
- **Typing always talks to the keeper.** No letter is a command. In Workers, Instruments and Settings a letter or a paste opens the chat and goes into the field. Only where something is chosen by itself, such as the boxes of the accounts and the keeper page, letters do nothing.
- **Enter on the empty field does what the screen offers**, and only what has been in sight for 0.6 s: an Enter meant for the screen before does nothing.
- **Nothing that was typed is lost.** While something is on its way the owner can write on, and what did not arrive comes back into the field. A paste that is longer than the field holds is said to be. Up and Down move in the text. From its first line Up brings back what the owner said before, the newest first and the goal last, and from the last line Down goes the other way, to what they were writing. What they change in it is new writing.
- **hx says what an instrument printed and never what it means.** It shows the last line, word for word.
- **Colour** marks what is blocked or failed, the lines that come into a file and those that go, and code within a text. Each vendor has one, on its accounts and on what is at work with them. How much of a limit is used goes from blue over violet and pink to red, and never through green, always with its number. The names of the accounts are plain where that is shown. The words say the same, and `NO_COLOR` counts.
- **Something turns** beside the sentence while an agent is at work.
- **The mouse** opens what it presses: a part at the top, a worker, an account list, the dashboard; in the settings, in the accounts and in a panel a first press chooses and a second one does it. The box of an account needs only one, and on the page of the accounts the keys at the foot can be pressed too. The wheel scrolls. What is marked in the talk or in the work of a worker is copied when the button is let go. The terminal's own selection still works with its key for that (Option in iTerm2). The keyboard can do all of it.

**Esc** on the chat stops the keeper, when it is at work: no worker and no call. It says "I stopped thinking. Tell me how to go on." and waits for the owner ([keeper](keeper.md#the-owner)). **Esc twice**, within 2 s (PROPOSED), lists what the owner has said in the place of the field, under the talk: the goal first and the newest last, each with its time under up to two lines of it (one line and no time in a low window), and at the end "(current)", which is chosen first and changes nothing. The list has at most 15 lines (PROPOSED), and scrolls. Enter on one shows it once more, says what going back does, and asks: `1. Rewind to this message` or `2. Never mind`, which leads back to the list. The window calls it to rewind, because "Go back" is what a panel says to leave it. Rewinding puts it into the field to be changed, and the talk shows only what stays; Enter then sends it from there, and Esc leaves everything as it was, with what stood in the field before. Everywhere else Esc goes back one step, and from a part to the chat.

**A new line** is Shift and Enter where the terminal can tell it from Enter: hx asks it once and then switches the keyboard protocol of kitty on. Elsewhere it is Ctrl+J. The keys at the foot name the one that works.

**Tab** goes to the next part, and Shift and Tab to the one before. While there is no goal it opens a small panel instead: `Go back`, `Accounts`, `Keeper`, `Leave`.

**Stop** ends every agent and every call at once. Then each instrument in use may run its `stop`, for at most 2 minutes, and its service ends ([services](instruments.md#services)). So the page is offline while the goal is stopped, and back at the same link when the owner goes on.

## Screens

| Screen | When | Shows |
|---|---|---|
| Accounts | none is selected, from the panel, or as a part | "Which accounts may I use?" over almost the whole window: [all of them](#the-accounts) with how much of each is used, what can be added, and what there is to say about the chosen one. The space bar selects and deselects, Enter goes on; on a row to add, and on a selected account that is signed out, Enter opens the sign-in. A new account is selected, and the cursor is on it. Boxes count when the owner goes on, and one account that is signed in has to be selected. Until then "Not saved yet" stands at the top, once there is a goal. Esc goes back without a change when the owner opened the list. Boxes that are not saved wait when the owner looks at another part, and it says so. A keeper that was chosen and not saved is dropped then, and it says that too |
| Taking an account out during work | the owner goes on, and agents of this goal are at work on an account that they deselected | "The keeper and 2 workers are at work with Claude 1. What they have done is kept either way.", and `Let them finish`, `Stop them now, in every project`, `Go back`. What stops is in [accounts](accounts.md) |
| Keeper | from the panel or the settings | "Who is the keeper?", with what holds now, also when the keeper named it, in three rows: the account (any, any of a vendor, or one), the model and the effort. Left and Right change a row, Enter saves, Esc goes back. The models and efforts are those that the tool lists, asked when the screen opens; "The usual one" names none; where hx takes an effort then, it says which: "The usual one, high". In Antigravity the effort is a part of the model's name |
| Goal | no open goal | "What do you want?", the field, where the work starts, with what is not in it, and who the keeper is. While something is typed the keys name the one for a new line |
| The parts | there is a goal | a line at the top with `Chat`, `Workers` (with the number of those at work), `Instruments`, `Accounts` and `Settings`, and at its right the link of the dashboard; under it the part in front |

### The accounts

**All at once.** The owner: "show all usages at once in a clever, beautiful and creative way for the account page". Each account on record is a column: its box, `[x]` or `[ ]`, its name, whose it is, and a field of 100 dots for its 5 hours and one for its week. One dot is one percent. They light up in a spiral from the middle outwards, each ring in the colour of its part, and the last ones shine: that is where the limit stands now. The number stands with each field, and when the limit starts again: "in 2h 05m" and the time, or in a small window only the time, and the day when that is more than a day away. The fields of an account that is not selected are dark. As many dots are lit as the number says; a little is 1 %, and not 0.

Instead of the fields stands what only the owner can change, "signed out" or "paid usage on", or "asking…" while a tool is asked and nothing is known yet. "not known" stands for one limit when the tool gave a number for the other one only, and for both when it gave none. An hx from before noted only the fullest limit, and not which it is: that is one field, between the places of the two, with "5h or week, unclear which". Before the tool has said the address of an account it is "connected", or "on this Mac" for the sign-in that a tool had here before hx. The tools are asked when the page is in sight, and again after 5 minutes (PROPOSED).

**What can be added** stands beside the title, or under it in a narrow window: one entry for each vendor. While there is no account it is the picture itself: a large sign for each vendor.

**Choosing.** Every arrow, Left and Up or Right and Down, leads through the accounts and then through what can be added; the mouse chooses by a press anywhere in a column. Under the picture, in quiet lines, stands what it does not say itself about the chosen one:

- its name, its address, and "not selected" when it is not;
- what keeps it from being used: "Signed out. Enter signs in.", "Paid extra usage is on. Switch it off in its settings; I check again.", "Used up until 14:20.", or "Not used until 14:20:" and why;
- "5 hours: again at 14:20, in 2h 10m", the same for the week, and each limit of a single model with its number: "opus: 42 %, again on 29 Dec 20:04, in 3 days";
- "At work: the keeper and 2 workers".

For what can be added it says what Enter does. There, and on an account that is not selected, stand the two things to know before hx may use it: "Switch off paid extra usage in the settings of each account first: hx cannot do that for you." and "Agents work under your own user, with full access to this Mac and the network. Nothing asks you first."

**Room.** The first of these that has room for all accounts (all sizes PROPOSED): dots with air between them and a soft light behind them, and digits three lines high; small fields without air, with such digits or with plain ones. A single account has the largest fields, beside each other. Where no field has room, each account is one line with ten dots for each limit, and in the narrowest window only the numbers, "–" for one that is not known; that list scrolls, and the chosen account is always in sight. What is said under it takes less room before it scrolls, with the wheel and Page Down; then the two things to know come right after the name. The light needs a terminal with all colours. Without colours a lit dot has another sign than one that is not.

**The dashboard** is an instrument `page` with a `serve` that is in use while the goal is not stopped. Its link, `http://localhost:4711`, stands at the top of every part, or only "Dashboard" where there is no room for it; a press opens it in the browser. When `services/page/trouble` has a line, "Dashboard is down" stands there and the line itself in the settings: a page is optional, so its trouble hides nothing of the work.

**Chat.** The talk takes the whole width, the oldest first, and the end is in sight. The wheel and Page Up go up in it; what comes meanwhile moves nothing that is read, and a small sign says how much is below. End, or what the owner says, brings the end back. In it stand, in their order:

- the goal and what the owner said, on a lighter ground, and what the keeper said. It writes Markdown, and that is shown: headings, lists, quotes, code, the lines of a change, tables, links with their address, and bold, italic and struck words. A table that is too wide has its cells broken, and in a window without room for that each cell is a line, "Checks: 41";
- what was done between two of those, in **one line**: "Worked for 3m 05s, 24.5k tokens, 12 commands, 3 files read, 2 tasks done". While the keeper is at it that is "At work: 12 commands", and under it what it does right now. When the last session in it ended before its time, the reason stands under it. When another model answered in it than the one that should have ([tools](tools.md#which-model-answered)), that stands under it too, once: "NAME answered in place of NAME." What the keeper says to itself is folded too, but not the last words of a session that the owner woke, or wrote to, and that told them nothing with `./ask say`: they may be the answer.

**Ctrl+O** opens those lines to the steps, then to all that was printed and changed, and then folds them again. What is in sight stays there. Opened, there stand in their order:

- what the keeper did, read from the raw stream of its tool while it grows ([tools](tools.md#what-a-session-does)): "Ran cargo test" with the first 3 lines that it printed, or the last 6 when it failed; "Edited app.py +3 −1" with up to 12 lines of the change; "Wrote notes.md 42 lines"; "Read 5 files" for files that were read one after the other; any other tool by its name. What still goes on is in the present, "Running cargo test", in the colour of the account. The command with which the keeper told the owner something is left out when it does nothing else: its words are there. A step has no time in the stream that hx trusts: it stands after what was there when the window first saw it, or after what was said before it when the window was closed;
- how each session of the keeper ended: "Claude 1 worked for 3m 12s, 24.1k tokens and 310.0k from its cache.", and why, when the owner stopped it, it failed, or the account was used up. What woke the keeper stands before it, when it was not the owner;
- each task that ended, with the first lines of what its worker said, and each instrument that was set or dropped, in one line.

What the owner took back by going back is not shown, nor what the keeper did after it; a window that was closed meanwhile leaves out every step of which it cannot tell. Of the sessions before the last 5 only what was said is shown (all numbers PROPOSED). Tokens are as the tool counts them: read anew and written, and apart from them what came from the cache.

Under the talk stand the [sentence](#the-sentence), with the time and the tokens of the keeper while it thinks, and the field. **Beside it**, in a window of at least 104 columns (PROPOSED): the keeper with its account, model and effort; each worker at work (`●`) with what it does right now, and each task that waits (`○`); how much of the accounts is used: under "5 hours" and under "Week" a line for each, with ten dots and the number, then those of which only one limit is known and not which, and those without numbers, with why; in a low window one line for each account with its two numbers; and the last result, "Last result, t3.2: 41 of 44 checks pass": the last call that had a version and ended by itself, and no other. In a narrower window the tasks, the last result and the fullest limit of each account, "Claude 1 75 % of 5h", stand under the sentence.

**Workers.** Every task: those at work, those that wait, and those that are over, the newest first. Beside the list, or under it in a narrow window: who is on the chosen one, with the model that was named and the effort it was given, for how long and with how many tokens, and under it, only when it happened, that another model answered; what it was asked, and what it does, in the same words as the opened talk; Ctrl+O shows all of what was printed, and less again.

**Settings.** The keeper, `Stop` or `Go on`, `Open the dashboard`, `End this, start something new` (it cannot be undone, so its words say it), `Leave, work goes on`. What is chosen stays chosen when a row appears; when it is gone, Enter does nothing.

**Instruments.** Every set, the newest first, each with its name, its time and the text that came with it, those of dropped ones too. Enter on one shows what changed since the set before of the same name, as `diff -ru` says it, and then its files as text. A link is shown as `-> ` and where it leads, and is not followed: it may lead out of the instrument. It only reads. The owner: "I just have to be aware of that, but I'm not accepting or refusing at harness level, but at the agent level".

## The sentence

The first row that applies.

| When | Sentence |
|---|---|
| stopped | "Stopped. Enter goes on." |
| trouble | the line in `log/trouble` while no engine runs, else "Less than 1 GB is free. I go on when there is room." (PROPOSED: the window looks at the disk itself) |
| an agent is at work, whatever the accounts say: others may share the one that is closed | "2 workers are on it.", or "The keeper is thinking." when it runs alone. After the owner stopped the keeper, "2 workers are on it. The keeper waits for you." |
| no account can start a session, and one is signed out | "Claude 1 is signed out. Enter signs in." |
| the same, and a vendor would bill extra usage | "Paid extra usage is on for Claude 1. Switch it off in its settings; I check again." |
| the same, and the accounts are closed | "Every account is used up until 14:20. I go on then." |
| the same, and the first to open rests after a session that failed | "The last session of Claude 1 failed: connection reset. I try again at 14:20." with the words of the tool: it is not used up (PROPOSED) |
| every open task names an account that only the owner can make usable | the sentence above on that account being signed out or billing extra usage, or "Claude 2 is not selected. Select it under Accounts, or tell me how to go on.", or "Claude 2 is not connected. Tell me how to go on." when it is gone |
| the owner stopped the keeper and has not written since | "I stopped thinking. Tell me how to go on." |
| nothing is left, and a version was given | "It is on branch hx/csv-export.", or "It is in the folder shop-csv-export. ..." |
| nothing is left | "No agent is at work. Tell me how to go on." A service may still run |
| else | what comes by itself |

PROPOSED: three sentences for the last row: "An instrument is at work." (while a call runs), "I go on at 07:10." (the keeper's time, or the next limit that ends) and "I go on in a moment."

`cargo run -p hx-tui --example alpha -- 80x24` prints all of them on made-up records.
