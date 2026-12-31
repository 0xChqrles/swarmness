# The window

`hx` opens one window on one goal in the current project, and opens it in [the chat](#before-the-start), with the field at the bottom left. Only while no account can be used it asks for one first. The window has parts, on the word of the owner: "once you send the keeper first prompt you enter the real UI, you have all the tabs available to see the settings, the usage on the right or somewhere else whatever, the workers too on a sidebar, the dashboard pinned somewhere too".

**What it may do.** The owner says something, [starts the work](#start), stops and goes on, adds and removes accounts, turns them on and off, names them, picks the keeper, starts something new, or leaves. There is nothing to approve: the owner said "I'm not approving anything, the keeper is me basically, I trust him, and if I want to be more involved I ask him to delegate me more decisions". What is said, the start and the end of a goal go to the engine, or under its lock when none runs, as an event with `by: owner` ([processes](processes.md#how-the-window-reaches-the-engine)). The window starts the engine of an open goal when none runs, unless the goal is stopped. Closing the window changes nothing. After a login the work goes on without it ([processes](processes.md)).

## Rules

- **Looking never writes.** Moving, scrolling and changing parts add nothing to the ledger. While the window has the focus it only leaves [a sign](processes.md#notifications) that the owner looks.
- **Paste is text**, or [an image](#images). It goes into the field. It is never a command and never sends anything.
- **Text from the ledger or a tool** loses its control characters before it reaches the terminal.
- **Typing always talks to the keeper.** No letter is a command, and one word at a time is: [`/start`](#start) before the work, and [`/goal`](#changing-the-goal) once it has begun. In Workers and Settings and on the page of the goal a letter or a paste opens the chat and goes into the field. Two places are no part of the talk: on the page of the accounts `a`, `r` and `x` do what they say, and on the page of the keeper letters do nothing.
- **Enter on the empty field does what the screen offers**, and only what has been in sight for 0.6 s: an Enter meant for the screen before does nothing.
- **Nothing that was typed is lost.** While something is on its way the owner can write on, and what did not arrive comes back into the field. A paste that is longer than the field holds is said to be. Up and Down move in the text, unless [files are offered](#names-of-files). From its first line Up brings back what the owner said before, the newest first and the goal last, and from the last line Down goes the other way, to what they were writing. What they change in it is new writing.
- **hx says what an instrument printed and never what it means.** It shows the last line, word for word.
- **Colour** marks what is blocked or failed, the lines that come into a file and those that go, and code within a text. Each vendor has one, on its accounts and on what is at work with them. How much of a limit is left goes from blue, when it is whole, over violet and pink to red, and never through green, always with its number. The names of the accounts are plain where that is shown. The part in front and a dashboard that runs have a light from blue to pink. The words say the same, and `NO_COLOR` counts.
- **Something turns** beside the sentence while an agent is at work.
- **The mouse** opens what it presses: a part at the top, a worker, an account list, the dashboard, what is watched, a result; in the settings, in a panel and among the workers a first press chooses and a second one does it. On the page of the accounts a press on a tile chooses it, and one press on a switch, a vendor, an answer or a key does what it says. The wheel scrolls. What is marked in the talk or in the work of a worker is copied when the button is let go. The terminal's own selection still works with its key for that (Option in iTerm2, Shift in most terminals on Linux). On Linux `wl-copy`, `xclip` or `xsel` takes what is copied; where none does, as over SSH, the terminal is asked to (OSC 52), and not every one can: the window says so. The keyboard can do all of it.

**Esc** on the chat stops the keeper, when it is at work: no worker and no call. It says "I stopped thinking. Tell me how to go on." and waits for the owner ([keeper](keeper.md#the-owner)). **Esc twice**, within 2 s (PROPOSED), lists what the owner has said in the place of the field, under the talk: the goal first and the newest last, each with its time under up to two lines of it (one line and no time in a low window), and at the end "(current)", which is chosen first and changes nothing. The list has at most 15 lines (PROPOSED), and scrolls. Enter on one shows it once more, says what going back does, and asks: `1. Rewind to this message` or `2. Never mind`, which leads back to the list. The window calls it to rewind, because "Go back" is what a panel says to leave it. Rewinding puts it into the field to be changed, and the talk shows only what stays; Enter then sends it from there, and Esc leaves everything as it was, with what stood in the field before. In a [draft](#before-the-start) there is no goal in the list yet, and the goal beside the talk goes back too. Once the work has begun the list has the goal, in the words that were started, and what was said since: nobody goes back to before the start. While files are offered Esc only closes their list. Everywhere else Esc goes back one step, and from a part to the chat.

**A new line** is Shift and Enter where the terminal can tell it from Enter: hx asks it once and then switches the keyboard protocol of kitty on. Elsewhere it is Ctrl+J. The keys at the foot name the one that works.

**Tab** goes to the next part, and Shift and Tab to the one before. While hx still asks which accounts it may use it opens a small panel instead: `Go back`, `Leave`.

**Stop** ends every agent and every call at once. Then each instrument in use may run its `stop`, for at most 2 minutes, and its service ends ([services](instruments.md#services)). So the page is offline while the goal is stopped, and back at the same link when the owner goes on.

**Let the work finish, then stop** is the slow one. The owner: "I think we need a way to stop without stopping the workers, like a slow stop, we let the current work finish, but we don't start anything new". It stands under `Stop` while an agent or a call is at work, and what ends and what waits is in [the engine](processes.md#the-slow-stop). Meanwhile the settings have `Go on`, which takes it back, and `Stop`, which does not wait. When it is over the goal is stopped like any other.

## Before the start

The owner: "it would be interesting to have the option to start a session with the harness by having a conversation with the keeper to define the goal"; "I'd also like it to open directly into a conversation interface with an LLM, similar to what Codex or Claude Code do. When you launch the tool, the prompt is immediately available in the bottom-left corner."

**It opens in the chat.** Without an open goal the window has the same frame as with one: the tabs, the field at the bottom left with its cursor, and beside the talk the place of the goal. So nothing jumps when the first words are sent. What is typed before hx has read the goal is in the field too. At the top of the talk stand a few quiet words: what to do, "Tell me what you want to do. We work it out together, and /start begins the work.", from where the work would start, "In shop, from the last commit (a1b2c3d), so without app.py, notes.md.", and with whom they talk, "You talk to the keeper: any account, with its usual model." Under it is nothing: no sentence, unless something keeps the owner from starting, such as a picked keeper that cannot serve.

**The first words open a draft.** The keeper reads the project, answers and asks ([what it is told](keeper.md#before-the-start)). A draft is one open goal like any other: it is there again when the window was closed, and `End this, start something new` ends it. The window says "It is your turn." while the keeper waits for the owner, and nothing turns then. What it says without `./ask say` right before it waits stands in the talk too, because it may be the answer.

### The goal takes shape

The keeper keeps the goal in a file, `goal.md`, and the window shows it as it changes, as Markdown. It is read once a second beside the drawing, as a file of an agent: its control characters are left out, no link is followed, and only the first 64 KB count (PROPOSED), after `/goal` beside as much as the goal had that was in force: the owner's own words are not cut. Of a longer one the page says that the rest is not shown and not started.

- **Beside the talk**, in a window of at least 104 columns, it has the whole sidebar, and two fifths of the window up to 64 columns (PROPOSED): in a draft there is no worker and nothing watched. A dashboard that is there from [the work before](#changing-the-goal) stays above it. The accounts are on their own page. Before the file is there the place says "It takes shape here while we talk." The lines that are new since the owner last wrote have a thin mark at their left. The window remembers what stood there before, so after it was closed nothing is marked until they write again. When something new is out of sight it scrolls there by itself, and the wheel scrolls it.
- **In a narrower window** one line under the sentence names it: "Goal  Orders as a file  ctrl+g opens it", with the first line that has words, or "Goal, changed" when it is not what it was when the owner last wrote.
- **Ctrl+G**, or a press on it, opens the whole goal as a page that only reads. Esc leads back. After the start the entry `Goal` in the settings opens it too, and at its foot stands "/goal change it".

### Start

`/start` begins the work, and only the owner can say it. "Go on" in other words is for the keeper, and starts nothing.

| Typed | Before the first words | In a draft |
|---|---|---|
| `/start` | says that words are missing | begins the work with the goal that is in sight. Without a `goal.md` that is the first words |
| `/start WORDS` | the words are the goal, and the work begins at once, without a talk | says the words too, and begins |
| `/` and a part of the word | Enter writes the word out, and begins nothing | the same |

Any other text with a slash is text for the keeper: a path, `/started`, or `/start` after other words. A command that has nothing to do is not said to the keeper either: the window says in one line "The work has already begun.", or for `/goal` "We are already working out the goal.", before the first words "Enter sends what you write: we work out the goal together.", and what stood behind it stays in the field without it.

While the word or a part of it is typed, a line above the field says what it does, and in a draft from where the work would start with what is not in it: that is looked up anew then, because the project may have changed during the talk. The key at the foot says "enter begin the work". In a draft "/start begin the work" stands at the foot as soon as there is a goal or it is the owner's turn, and can be pressed. What is typed in the field stays there then. While the owner puts something [in other words](#rules), `/start` begins nothing and stays in the field with the reason: the goal goes back too.

What the owner saw is what goes on record: the window sends the text that it shows. A start that does not arrive, or that is refused because the project cannot be copied, comes back into the field with the reason. When the keeper that was picked cannot serve, Enter opens the page to pick another one, and the word stays. In the talk stands "/start" and under it that the goal is under Settings.

### Changing the goal

The owner: "now we should need a way to redefine goal, it stops all workers but you can then redefine a goal without losing all the aquired mesures and maybe instruments"; "is it intuitive? I mean a new user understand that easily? Without any annoying stuff for power users?"

`/goal` stops the work and leads back to the talk about the goal; what becomes of the work is in [the keeper](keeper.md#changing-the-goal). It is found as `/start` is: with `/` or a part of the word a line above the field says what it does, "/goal  stops the workers, and we change the goal together", and under it "Measurements and instruments stay. For a small change just tell me." Nothing asks whether they are sure, and nothing about it stands in the chat before a `/` is typed.

| Typed after the start | What it does |
|---|---|
| `/goal` | the work stops, and it is the owner's turn. No model is called |
| `/goal WORDS` | the same, and says the words |
| `/` and a part of the word | Enter writes the word out, and does nothing else |

"/goal change it" at the foot of the page of the goal, or a press on it, puts the word into the field, before what is typed there, and no more. While the owner puts something [in other words](#rules), `/goal` does nothing and stays in the field with the reason. One that is refused, or that does not arrive, comes back into the field with the reason, also from an engine of before the update.

The talk is the one of a draft, and all of [Before the start](#before-the-start) holds, but for this:

- The goal that was in force is beside the talk from the first moment, and what is new since then is marked, also after the window was closed, until the owner has written once more.
- In the talk stands "/goal", and under it "The work stopped. Measurements and instruments stay." What the agents did, and that their tasks were stopped, stands above it. A goal that began without a talk stays at the top, and one that was put in other words during the work stays where that was said. Each later `/start` and `/goal` stands there too, and under a later `/start` "The work goes on."
- After `/goal` alone the sentence is "It is your turn. Tell me what should change."
- Nothing is copied, so nothing is said of the last commit. `/start` "goes on with the goal as it was", or "as it stands now" when it was changed, and the keys say "/start go on with the work". That is also how the owner changes their mind.
- The dashboard is online, and in the settings are the last result and the instruments. Where the goal stood is not shown: that was about the work before. It is there again when the work goes on with the same goal.
- Going back ends at the last `/goal` or `/start`. While nothing was said since, it is not offered. Up in the field still brings back all that was said, and the goals that were in force: that only copies.
- `/goal` alone asks nobody, so it also stops the work while the keeper that was picked cannot serve.
- While a call from before runs, the settings say `Leave, work goes on`.

## Images

An image that the owner copied goes into the field with Ctrl+V, and so does an image file that is dropped on the window. It stands there as `[image 3]`, in the talk too: a piece of the text, which is deleted like any other. Only what is still in the text when it is sent is kept, as a file [with the goal](records.md#the-images). It works for the first words, behind `/start`, and for words that replace earlier ones. Up to then the window holds the image itself, and no file, so nothing of it is left behind when the window is closed.

- **From the clipboard.** A Mac is asked with `osascript`; Linux with `wl-paste` under Wayland, where `WAYLAND_DISPLAY` is set, and else with `xclip`, always for a PNG. An empty paste does the same as Ctrl+V: some terminals send one for their own key when no text is copied. Of a file that was copied on a Mac its path counts, because the clipboard has only the picture of its kind. Without an image the text is put in. When there is neither, or the program is missing or does not answer for 10 s (PROPOSED), one sentence says so. It is the clipboard of the computer that hx runs on, not the one at the other end of SSH. The window goes on drawing meanwhile, and Enter sends nothing until it is there: it belongs to these words, and goes into the field whatever is in front by then.
- **Dropped.** A terminal pastes the path of a file that is dropped on it, whole, in quotes or with backslashes. When the paste is the whole path of one file that is there, and it is a `png`, `jpg`, `jpeg`, `gif` or `webp` by its name, it is taken as an image. Any other paste stays text, also two paths at once.
- **At most 20 MB** (PROPOSED). Of a larger file only the path goes into the field, and the window says so: the keeper can read it there.

## Names of files

An `@` at the start of a word and one letter or more offer up to 6 files of the project (PROPOSED): those whose path holds these letters in this order. A file whose own name holds them goes before one that needs its folders for that, and a short path before a long one. Large and small letters are the same.

Up and Down choose, Tab, Enter or a press takes one: its path stands behind the `@` then, with a space after it. Esc closes the list for this `@` and does nothing else. While the list is there the keys at the foot are its own. Without a file that fits, when the whole path is typed, in a word that Up or Down led to or that hx put back into the field, and for an `@` inside a word, such as in an address, there is no list, and every key does what it does else.

The list stands right above the field. It covers what stands there, so nothing moves.

The files are those that `git ls-files` names, tracked and new, without what git ignores for the owner. Without git, or when it names none, they are the files of the folder and those below it, without hidden ones. At most 100,000 are looked at (PROPOSED), those near the top first. They are read when the first `@` is typed, and again when one is typed a minute later (PROPOSED), beside the drawing.

## Screens

| Screen | When | Shows |
|---|---|---|
| Accounts | there is no goal and none that is on is signed in, or as a part | [a tile for each account](#the-accounts) with how much of it is left, and a free one to add another. When hx opens it by itself "Which accounts may I use?" stands above them, without the tabs, and Enter goes on to the chat when one that is signed in is on. As a part Esc leads back to the chat. A keeper that was chosen and not saved is dropped when the owner looks at another part, and it says so |
| Turning an account off during work | agents of this goal are at work with it | in the place of its tile "Turn Claude 1 off?", "Keeper and 2 workers are at work on it. This counts in every project. The work is kept either way.", and `Let them finish`, `Stop them now`, `Leave it on`. What stops is in [accounts](accounts.md) |
| Removing an account | `x` on it | in the place of its tile "Remove Claude 2?", its address, "hx signs it out and forgets it.", who of this goal is at work on it, "What runs on it stops in every project. The work is kept. Your account at the vendor stays as it is.", and `Keep it`, which is chosen, and `Remove it`. Meanwhile its tile says "Being removed", and all else goes on: the owner can write, stop and turn other accounts on and off |
| Keeper | from the settings | "Who is the keeper?", with what holds now, also when the keeper named it, in three rows: the account (any, any of a vendor, or one), the model and the effort. Left and Right change a row, Enter saves, Esc goes back. The models and efforts are those that the tool lists, asked when the screen opens; "The usual one" names none; where hx takes an effort then, it says which: "The usual one, high". In Antigravity the effort is a part of the model's name |
| The parts | an account can be used, or there is a goal | [the tabs](#the-tabs) at the top, and under them the part in front; and the place of [the dashboard](#the-dashboard) |

### The tabs

The owner: "it's very basic and minimalist for now, which is cool but it can be a bit more user friendly and beautiful".

`Chat`, `Workers`, `Accounts` and `Settings` stand at the top as small tiles, and each can be pressed on all of its lines. The one in front is raised, its name is white, and a light from blue to pink lies under it, the same on every part. A number on `Workers` says how many are at work, on a ground that slowly changes meanwhile, and `!` on `Accounts` that a limit of an account that is on is used up, by its number or because a session ended at it. An account that only stops before its vendor bills has none. Where nothing goes on there is no sign.

After the tabs stand the keys, "tab next" and "shift+tab previous", where there is room; elsewhere the line at the foot of the chat says "tab next page". It is never in both places, and nowhere while a question is open, [a name is typed](#the-accounts) or [files are offered](#names-of-files): they do nothing then, or something else. No letter and no digit changes the part: they go to the keeper.

They take 3 lines in a window of 31 lines or more, 2 from 20 lines on, and else 1 (all sizes PROPOSED). In a narrow window the signs lose their ground, and then the names that are not in front are shortened: `Work`, `Accts`, `Set`. Which form it is does not depend on the dashboard. Without colours the tiles have no ground: the name in front is bold, with the row of `▀` under it, or turned around where there is only one line.

### The dashboard

It is made only when the owner or the keeper wants one. It is an instrument `page` with a `serve` that is in use while the goal is not stopped. Its place is there before it is: the owner did not see that there can be one, and then asked for "a bigger placeholder in a dashed square maybe that would be at the top of the sidebar".

One rule holds for it, for the tabs and for the tiles of the accounts: **dashes are a place that is free, a tile is a thing that is there, and light is what is alive.**

| | The square at the top of the sidebar | A press |
|---|---|---|
| there is none | a frame of dashes, with "+ Dashboard", `Ask for it` at its right, and "A web page to follow this goal." under it | opens the chat with the words for it in the field, to change and to send: "Build me a dashboard: a web page that shows how it is going. Keep it up to date." |
| it runs | the same place as a tile, with "Dashboard", `Open` at its right, and its link `http://localhost:4711` under it | opens it in the browser. Where none can be opened, as over SSH, the window says so, and the address |
| `services/page/trouble` has a line | the tile without light, with "Dashboard is down", `See why` at its right, and "It cannot be opened now." under it | opens the settings, where the line itself stands. A page is optional, so its trouble hides nothing of the work |

It has two lines of words and no picture: the owner found one of dots "useless and ugly". It has the same size in all three, so nothing moves when the dashboard comes. It is the first thing that gives way: it loses its second line, where the keeper below has one line too if that is wide enough, and then the frame, until where it stands, what is watched, the workers, the accounts and the last result are in sight as far as they can be.

Where there is no sidebar, on every other part and in a window under 104 columns, a small one stands at the right of the tabs, and never both: "+ Dashboard", "Dashboard" with its address where there is room, or "Dashboard is down", which is "Dashboard !" in little room. In the narrowest windows only the settings have it, as `Ask for a dashboard` or `Open the dashboard`. While the goal is stopped and there is none it stands nowhere: nobody would build it. It is the same while the goal is a draft.

### The accounts

The owner: "it's now important to make sure we understand in a ms if 10% means 10% left or 10% used, and if it's weekly or 5h, and it should feel intuitive to enable/disable a sub, and also to add/remove a new sub". And: "I prefer to imagine the colored dots as credits that I use, and as the progress bar reduces I have less tokens left, so we should display n% left".

**A tile for each account**, all at once: its name, its switch, whose it is, who of this goal is at work with it, and its two limits. "5 hours" is the large one: `39% LEFT`, a solid bar of three lines, and "resets in 2h 05m". "Week" is one line under it, "80 % left" with "resets 29 Dec", or "resets in 22h" within a day, and a thin bar. With 15 % left or less (PROPOSED) the week has a thicker bar and a bold name: it would stop the account for longer. **"left" stands with every percentage of the window**, and what is used is written nowhere. A little used is 99 % and not 100, a little left is 1 % and not 0. **The bar is credits**: it is full when nothing is used, it gets shorter from the right, and what is left stands at the left, as in a battery. Its colour says how much that is: a full bar is blue to its end, and the last of it is red. Its left end is a little bluer than the number. A limit that is used up is one red field in the place of the bar, `0% LEFT` and "Used up until 14:20"; while the week is used up the 5 hours have no colour.

**A plan without a 5-hour limit** has a large ∞ and "no limit" there, without a bar, and its week stands as in every other tile: the place and the form tell which limit it is. hx [notes that](accounts.md#which-account-serves) from a whole answer of the tool. 5 hours that are over, or that were not read, are "not known yet".

**The switch** says "on" or "off", and has its knob at the other end. Space, or a press on it, turns the account on or off, and it is on record at once: nothing waits to be saved. Only agents at work with it are asked about first. An account that is on and cannot be used says "paused" there; one that is off says "off", whatever else is wrong with it. One that is off is grey, and who is still at work on it is "finishing".

**In the place of the limits** stands what only the owner can change: "Signed out", where Enter opens the sign-in. "checking…" stands while a tool is asked and nothing is known yet, and "not known yet" for a limit that the tool gave no number for: it has no bar, because an empty one would say that all is used. An hx from before noted only the fullest limit, and not which it is: "5 hours or week", "not known which". Before the tool has said the address of an account it is "signed in", and the sign-in that a tool has here anyway is "signed in without hx". The tools are asked when the page is in sight, and again after 5 minutes (PROPOSED).

**Paid usage.** On an account with [paid usage](accounts.md#paid-usage) the limits stand as on every other. Its tile says "Stops at 10 % left" beside who is at work, where there is room, and "Stopped until 14:20" when it has, or only "Stopped". Under the keys stands the whole of it: "Paid usage is on. I stop at 10 % left.", "Stopped at 10 % left until 14:20, so that nothing is billed.", or "Paid usage is on and what is left is unknown. I ask at 14:20." The tile of that last one says "Waits until 14:20", and once that time has passed "Asks first": "I ask before I use it." Where a session was billed or nothing is left, the sentence promises nothing: "Stopped until 14:20: paid usage is on." For a limit without a time, 14:20 is when the tool is asked again. Beside the talk there is only "stopped" after its name, where each limit has a line of its own, and nothing before that. A model that was billed is under the keys too: "Not used with NAME until 14:20: usage beyond the plan was billed."

**Adding.** The last tile is free, with an edge of dashes: `a` or a press on it opens the choice of a vendor there, and Enter its sign-in. The new account is on, and chosen. While there is no account the page is that choice, with a large sign for each vendor.

**Removing.** `x` asks, and then [removes](accounts.md) the account. The sign-in that a tool has here anyway has "Can be turned off, not removed." instead. One whose removal did not come to its end says "Not removed yet", nothing uses it, and `x` tries again.

**Naming.** `r` puts a small field behind the vendor of the chosen account, in the place of its number: "Claude work▏". What is typed or pasted goes into it, at most 12 columns wide, where a wide letter takes two; it is one line, without control characters and with one space at a time. Enter keeps it, Esc leaves it as it was, and an empty one gives the number back. Every other key is text or does nothing meanwhile, and another part of the window closes the field. Every account that is not on its way out can have a name, also the sign-in that a tool has here anyway. From then on the name stands wherever the window names that account. Where it has no room the vendor is shortened first: "Antigrav… work". A question about an account says the whole name, in two lines if it must. Where the keeper is picked and named no address stands, so the number follows a name that another account has too: "Claude work (2)". An account that is gone has its number. When it is connected again [its name comes back](accounts.md#numbers-and-names).

**Choosing.** The arrows go from tile to tile as they stand, and the chosen one is lifted; the keys that count for it stand at the foot, and in it where there is room. Under the keys, quietly and only for the chosen one, stands what its tile has no room for:

- "Used up with NAME until 14:20.", or "Not used until 14:20:" and why;
- each limit of a single model: "opus: 58 % left, resets in 3 days.";
- in a small tile when its limits start again, whose it is and who is at work with it.

It begins with the name of the account.

There, on an account that is off and where one is added, stands what to know before hx may use it: "Agents have full access to this computer." Nothing is said about paid usage where the vendor does not say that it is on.

**Room.** The tiles stand in three columns, in two under 76 and in one under 50 cells, and are as large as there is room for (all sizes PROPOSED). Where one line is over it is air between the tabs and the tiles. The chosen tile names the keys that remove and rename it only where that costs no air; the line of keys names them anyway. Where that has no room the arrows go first, then its words get shorter, and then `r` goes. In less room the bar of the 5 hours has two lines, and one in a low window, where the number is plain, then the address, the agents and the times go to the line under the keys, and then the page scrolls with the chosen tile in sight. That line scrolls with the wheel and Page Down. Without colours a switch is `[on  █]` or `[█ off]`, what is left of a bar is thick and what is gone is thin, and the chosen name or answer is turned around.

### The talk and the other parts

**Chat.** The talk takes the whole width, the oldest first, and the end is in sight. The wheel and Page Up go up in it; what comes meanwhile moves nothing that is read, and a small sign says how much is below. End, or what the owner says, brings the end back. In it stand, in their order:

- the goal and what the owner said, on a lighter ground, and what the keeper said. A goal that came out of a talk has "/start" there, where the owner began it, and "/goal" where they [changed it](#changing-the-goal). It writes Markdown, and that is shown: headings, lists, quotes, code, the lines of a change, tables, links with their address, and bold, italic and struck words. A table that is too wide has its cells broken, and in a window without room for that each cell is a line, "Checks: 41";
- what was done between two of those, in **one line**: "Worked for 3m 05s, 24.5k tokens, 12 commands, 3 files read, 2 tasks done". While the keeper is at it that is "At work: 12 commands", and under it what it does right now, or "Retrying, try 54" while its tool [gets no answer](tools.md#a-tool-that-gets-no-answer), also under what the owner wrote since; that stands in the same way for a worker, beside the talk and under Workers. When the last session in it ended before its time, the reason stands under it. When another model answered in it than the one that should have ([tools](tools.md#which-model-answered)), that stands under it too, once: "NAME answered in place of NAME." What the keeper says to itself is folded too, but not the last words of a session that the owner woke, or wrote to, and that told them nothing with `./ask say`: they may be the answer.

**Ctrl+O** opens those lines to the steps, then to all that was printed and changed, and then folds them again. What is in sight stays there. Opened, there stand in their order:

- what the keeper did, read from the raw stream of its tool while it grows ([tools](tools.md#what-a-session-does)): "Ran cargo test" with the first 3 lines that it printed, or the last 6 when it failed; "Edited app.py +3 −1" with up to 12 lines of the change; "Wrote notes.md 42 lines"; "Read 5 files" for files that were read one after the other; any other tool by its name. What still goes on is in the present, "Running cargo test", in the colour of the account. The command with which the keeper told the owner something is left out when it does nothing else: its words are there. So is the one with which it waits for them, and while the talk is folded that it wrote down the goal. A session that only talked has no line on how long it worked: it has mostly waited. A step has no time in the stream that hx trusts: it stands after what was there when the window first saw it, or after what was said before it when the window was closed;
- how each session of the keeper ended: "Claude 1 worked for 3m 12s, 24.1k tokens and 310.0k from its cache.", and why, when the owner stopped it, it failed, or the account was used up. What woke the keeper stands before it, when it was not the owner;
- each task that ended, with the first lines of what its worker said, and each instrument that was set or dropped, in one line.

What the owner took back by going back is not shown, nor what the keeper did after it; a window that was closed meanwhile leaves out every step of which it cannot tell. Of the sessions before the last 5 only what was said is shown (all numbers PROPOSED). Tokens are as the tool counts them: read anew and written, and apart from them what came from the cache.

Under the talk stand the [sentence](#the-sentence), with the time and the tokens of the keeper while it thinks (in a draft the time since the owner wrote), and the field. **Beside it**, in a window of at least 104 columns (PROPOSED), under the square of [the dashboard](#the-dashboard): [where it stands](#where-it-stands); the keeper with its account, model and effort; each worker at work (`●`) with what it does right now, and each task that waits (`○`); [what is watched](#what-is-watched); how much of the accounts is left: under the name of each a line for its 5 hours and one for its week, with a bar, thicker for the 5 hours, and "39 % left", or what is wrong with it; where there is no room for that, under "Left" one line for each account, "5h 39 %  week 80 %"; and the last result, "Last result, t3.2: 41 of 44 checks pass": the last call that had a version and ended by itself, and no other. A press on it shows [what that version changed](#a-result). Of a plan without a 5-hour limit it says "no limit" there, and on one line only the week. In a narrower window the status stands above the sentence, and the tasks, what is watched, the last result and the limit of each account with the least left, "Claude 1 5h 25 % left", stand under the sentence.

**Workers.** Every task: those at work, those that wait, and those that are over, the newest first. Beside the list, or under it in a narrow window: who is on the chosen one, with the model that was named and the effort it was given, for how long and with how many tokens, and under it, only when it happened, that another model answered; what it was asked, and what it does, in the same words as the opened talk; Ctrl+O shows all of what was printed, and less again. When the chosen task left a version, Enter shows [what it changed](#a-result), since the version that the task began with; the keys name it then.

**Settings.** The keeper, `Stop` or `Go on` once the work has begun, `Let the work finish, then stop` while something is at work, and in its place `Go on` over `Stop` once that is chosen, `Open the dashboard` or `Ask for a dashboard`, `Read the last result` once a version was given, with its id and where it is, `Instruments` once there is a set, `Goal` with its first line, which opens [the whole of it](#the-goal-takes-shape), `Notifications`, which is `on` or `off` for every project and which Enter turns ([what they say](processes.md#notifications)), `End this, start something new` (it cannot be undone, so its words say it), `Leave, work goes on`, or `Leave` when nothing does. What is chosen stays chosen when a row appears; when it is gone, Enter does nothing. Under the rows stands why the dashboard is down; in little room the rows scroll and it stays.

**Instruments**, a page of the settings, where Esc leads back to. Under its name stands why a service is down, in at most half of the room. Then every set, the newest first, each with its name, its time and the text that came with it, those of dropped ones too. What is chosen stays chosen when a new one comes. Enter on one shows what changed since the set before of the same name, as `diff -ru` says it, and then its files as text. A link is shown as `-> ` and where it leads, and is not followed: it may lead out of the instrument. It only reads. The owner: "I just have to be aware of that, but I'm not accepting or refusing at harness level, but at the agent level".

### Where it stands

After a day of real use more than a quarter of what the owner wrote was "status?" or "ETA?". So the last [`./ask status`](keeper.md#requests) of the keeper stands beside the talk, in its own words, and under it how old it is, faint: "12 min ago". It is plain, and an old one is seen to be old by that alone. It stays when the owner goes back in the talk, when the goal is stopped and when the window was closed, until the keeper says another one. Only while [the goal is changed](#changing-the-goal) it is not there, and after a start with another goal it is gone.

It stands in the sidebar between the dashboard and the keeper, in at most 3 lines, and what is longer ends with `…`. Without a sidebar it is right above the sentence, in one or two lines with its age at the end. When there is little room it goes after the dashboard and after what is watched, and before a worker or an account does. It gets shorter first, down to one line, and when the sidebar has no room for that either it stands above the sentence there too. There it keeps one line, however many tasks there are: the list of those says "and 8 more". Without one there is nothing in its place, no head and no air.

### A result

What a version changed can be read in the window, for a project with git and without. It only reads, and there is nothing to approve: taking the branch is up to the owner.

| Where it opens | What it shows |
|---|---|
| `Read the last result` in the settings, or a press on "It is on branch hx/csv-export." under the talk | the version that was given last, since the start |
| a press on "Last result, t3.2: ..." beside or under the talk | the version that it names, since the start |
| Enter, or a second press, on a task under Workers | the last version of the task, since the one that it began with |

Esc leads back to where the owner came from.

First stands what it is and how much, "t3.2, since the start  4 files, +120 −31", then each file with its own numbers, and then the lines of each, in the colours that an edit has in the talk. A file with another name is one line, "ropes.md → left-out/ropes.md". One that is no text says "not text". "Nothing changed." stands alone.

Of a large change the first 200 files are named, and "and 57 more" counts the others. The first 256 KB of the lines are read, with those around them that stayed, and at the end stands how much is missing: "Not shown: 9307 more changed lines." (both numbers PROPOSED). The numbers at the top count everything. "One moment" stands there while it is read, and the owner can go on meanwhile. How git is asked is in [versions](instruments.md#versions).

### What is watched

Instruments are how the keeper works, and the owner has nothing to do there: "I've spent 24h using the harness, and I never needed to open the tab". So they have no part of their own. One line in the chat names the [services](instruments.md#services) in use, without the dashboard, which has its place: "Watching  feed, queue". What has no room is counted, "feed, queue and 2 more". One whose `services/NAME/trouble` has a line stands first and is red: "Watching  queue is down, feed". A press on the line opens the page of the instruments in the settings, where the trouble itself stands.

Without such a service there is no line and no air for it, nor while the goal is stopped or no engine runs: nothing is watched then. In the sidebar it stands between the workers and the accounts, and elsewhere after the tasks under the sentence. When there is little room only the dashboard gives way before it, and under the talk nothing does. While one is down it stays, and the workers and the accounts give way.

## The sentence

The first row that applies. Before the first words none stands there but the ones that say what keeps the owner from beginning.

| When | Sentence |
|---|---|
| stopped | "Stopped. Enter goes on." |
| trouble | the line in `log/trouble` while no engine runs, else "Less than 1 GB is free. I go on when there is room." (PROPOSED: the window looks at the disk itself) |
| the owner [lets the work finish](#rules) | "2 workers are on it. Nothing new starts, and then I stop." In the place of the first sentence also "The keeper is thinking.", "An instrument is at work." or "The work is done." |
| the keeper that was picked cannot serve, and none is at work: one that waits for the owner is not | "NAME is not available as the keeper. Antigravity 1 is signed out. Enter picks another keeper. Or bring it back under Accounts." In the place of the second sentence also: it is off, or it is not connected. When it comes back by itself: "Antigravity is used up until 14:20.", what is said of [paid usage](accounts.md#paid-usage) below, or "I try again at 14:20: the last session failed.", and at the end "Or wait, and I go on then." Enter sends nothing then: it opens the page of the keeper, also when something is typed, which stays in the field. From there Enter and Esc lead back to the chat |
| a [draft](#before-the-start), and the keeper waits for the owner | "It is your turn." Also when that keeper has ended and nothing was written since. After [`/goal`](#changing-the-goal) alone "It is your turn. Tell me what should change.", and later in that talk, while a call from before still runs, "It is your turn. An instrument is still at work." |
| an agent is at work, whatever the accounts say: others may share the one that is closed | "2 workers are on it.", or "The keeper is thinking." when it runs alone. After the owner stopped the keeper, "2 workers are on it. The keeper waits for you." |
| there is a goal, and no account is on | "No account is on. Turn one on, or add one, under Accounts." |
| no account can start a session, and one is signed out | "Claude 1 is signed out. Enter signs in." |
| the same, and the first to open stopped before its vendor bills | "Claude 1 stopped at 10 % left until 14:20, so that nothing is billed. I go on then." Also "Paid usage is on for Claude 1, and it does not say how much is left. I ask again at 14:20.", without "I go on then.", and "Claude 1 was billed beyond the plan, so I stopped it until 14:20. I go on then." |
| the same, and the accounts are closed | "Every account is used up until 14:20. I go on then." |
| the same, and the first to open rests after a session that failed | "The last session of Claude 1 failed: connection reset. I try again at 14:20." with the words of the tool: it is not used up (PROPOSED) |
| every open task names an account that only the owner can make usable | the sentence above on that account being signed out, or "Claude 2 is off. Turn it on under Accounts, or tell me how to go on.", or "Claude 2 is not connected. Tell me how to go on." when it is gone |
| the owner stopped the keeper and has not written since | "I stopped thinking. Tell me how to go on." |
| nothing is left, and a version was given | "It is on branch hx/csv-export.", or "It is in the folder shop-csv-export. ..." |
| nothing is left | "No agent is at work. Tell me how to go on." A service may still run |
| else | what comes by itself |

PROPOSED: three sentences for the last row: "An instrument is at work." (while a call runs), "I go on at 07:10." (the keeper's time, or the next limit that ends) and "I go on in a moment."

`cargo run -p hx-tui --example alpha -- 80x24` prints all of them on made-up records.
