# Accounts

The owner wants one pool of accounts, used evenly and to the full, that is connected once. Which of them serve can change at any time. The code is `hx-adapters/src/accounts.rs`.

| File | Content |
|---|---|
| `accounts/<id>/` | the tool's own folder. `<id>` is `claude-1`, `codex-1`, `agy-1` |
| `keeper.json` | who the owner wants as the keeper, and when they said it |
| `accounts/<id>.json` | the vendor, whether it is signed in and since when, whether it is the sign-in of this Mac (`already_here`), whether hx may use it (`selected`), whether what runs on it has to end (`stop`), and its limits. Several goals change it: each reads it, changes it and writes it under the lock of `accounts/.lock`, which is held only for that |

- **Connecting.** Signing in is the owner's yes to the account being used. The page of the accounts asks them to switch off paid extra usage first. Then the tool's own login command (`claude auth login`, `codex login`, `agy login`) runs in the owner's terminal, in the account's folder. hx never sees the sign-in. Afterwards the tool is asked for its status, exit code first. For Codex, `config.toml` keeps the sign-in in the account's folder.
- **The sign-in of this Mac.** An account may be the one that the tool has here anyway, taken without a new sign-in. When the window opens, each installed tool without such an account is asked for its status, and one that is signed in is noted, not selected: nothing uses it before the owner selects it. hx then sets no account variable at all. A first start needs no sign-in that way. The tool's own use by the owner and the sessions of hx share its allowance.
- **Whose it is.** The tool says the address: `claude auth status --json`, `account/read` of the app server of `codex`, `agy login --status`. The window shows it ([the accounts](window.md#the-accounts)) and hx writes it nowhere. What is used is asked as before a session, also of an account that is not selected; no model is called.
- **Selecting.** The owner can change it at any time, also during work, and it counts for every goal. An account that is selected serves from the next start on. On one that is not selected nothing starts. What runs on it finishes, or, when the owner says so, ends at once in every goal: the work is kept, the task is open again and goes on with another account, and a keeper is started again with the same reasons. A task that names an account that is not selected waits, as for one that is signed out, and a new one that names it is refused.
- **The owner's keeper.** They can choose the account or the vendor, the model and the effort, for every goal. It counts from the next session of the keeper on. A keeper can still name another one ([requests](keeper.md#requests)): what was said later counts. While it cannot be used, any other account serves. After a failure it is tried again when its rest is over: only the owner takes it back.
- **What a task or the keeper can name** is `claude`, `codex`, `agy` or one account (`claude-2`), with `/NAME` for a model and `@EFFORT` after it, such as `claude/NAME@high`. hx knows no names of models, and of efforts only the one that it takes when nobody named one, `high` for `claude` and `codex` ([tools](tools.md#how-each-is-started)). Else it hands on what is said. What there is to choose, for the owner's screen and for `./ask look ACCOUNT`, it asks the tool (`initialize` of `claude`, `model/list` of the app server of `codex`, `agy models`; no model call). If no account is open for it, that task waits and others go on; the keeper is served by another one.
- **After a session.** A limit closes the pair of account and model, as named, until the reset. Without a time, and after a throttle or a failure, it is closed for 10 minutes (PROPOSED). A failure with a named effort closes only the pair of model and effort: the tool may not know it. The effort that hx took by itself does not count as named, here and where a keeper that failed is forgotten. A lost sign-in is only cleared by a finished sign-in of the owner, because a status command may still say "signed in". A session that began before that sign-in does not sign the account out again.

## Which account serves

Work goes on until an account says that it is used up, then on another account. Of the open accounts, the one with the fewest running sessions of this goal goes first; then the one with the lowest used part of its fullest window; then the one that has rested longest. What the tool says is kept for each limit by its name, `five_hour` and `week`; one for a single model keeps its own. A session that heard of one limit says nothing about the others. In `agy` the models of other vendors have limits of their own: they are kept apart (`others`), `./ask look` shows them, and they count neither for this choice nor in the window. The used part is that of the fullest limit that has not begun again, and 0 when none is known. There is no limit on the sessions of an account, and none is kept free for the keeper (2026-12-26). The owner: "if it infers I want 10 workers on it, then lesgo I guess". The first real goals had three tasks for three accounts, and two of them waited for more than ten minutes. An account that is used up says so itself.

**What is named waits.** A task for `claude/NAME` waits until an account of that vendor is open for that model, one for `claude-2` until that account is open, and tasks after it go on. When only the owner can open it, the keeper and the owner are told ([keeper](keeper.md#what-wakes-the-keeper)). The keeper does not wait: while the one that it named for itself cannot be used, any other account serves, so that the owner is always heard.

**After a session.** What the tool reported about its windows is noted on the account. Each tool is asked once, after a session that ended by itself.

| How it ended | The account |
|---|---|
| limit | closed for that model until the reset; without a time, for 10 minutes (PROPOSED). The reset of a limit that was read as full goes before the time in the tool's words, but not in `agy`: there it can be the limit of other models |
| throttle, failure | closed for that model for 10 minutes (PROPOSED) |
| signed out | out of use until the owner connects it again; nothing, if they did so after the session began |
| anything else | as it was |

The other sessions on that account go on, and end by their own limit. One that ends well does not open the account again, and a shorter time does not take the place of a longer one.

**Paid usage.** An account whose vendor says that it would bill usage beyond the plan is not used, and it is asked again until that is off ([limits](tools.md#the-limits-and-paid-usage)). This is read from the vendor. Before a session the reading must be recent.

**Room on the disk.** With less than 1 GB free nothing starts.
