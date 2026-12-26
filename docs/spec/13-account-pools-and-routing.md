# 13. Account pools, usage-driven routing, and Linux VPS operations

This file specifies four post-M6 capabilities that extend the flat-rate subscription harness for multi-account capacity management, automatic usage-driven dispatch, owner-confirmed routing proposals, and first-class Linux VPS deployment:

- **D65:** Multi-account subscription pools with per-slot `%` quota share allocation and per-slot attestation.
- **D66:** Fleet resource dial and pure deterministic usage-driven smart routing with explicit task-type overrides and D62 unsteered-lane exemption.
- **D67:** Strategist `route` proposals (`action = "route"`), always staged for explicit owner confirmation (`hx proposal accept`).
- **D68:** First-class Linux `bwrap` (bubblewrap) stage sandbox alongside macOS Seatbelt, plus `systemd` and `launchd` service unit generation (`hx service print`).

This document is an amendment: decisions **D65 to D68** of [decisions.md](../decisions.md), taken after the founding issue ([FOUNDING_ISSUE.md](../FOUNDING_ISSUE.md)), the any-goal amendment ([11-goals-and-judges.md](11-goals-and-judges.md)), and the strategic-partner amendment ([12-strategist-and-owner-loop.md](12-strategist-and-owner-loop.md)). It does not remove or weaken any prior invariant: zero API keys (D30), per-account overflow-off attestation (D30), privacy clearance and `sealed_to` isolation (D35, D36), deterministic pure verdict rules (D22, D45), and the unsteered exploratory lane (D62) all hold unconditionally.

**Everything on this page is PROPOSED** unless it restates a numbered decision: field names, defaults, scoring weights, and command lines.

**A goal started with `hx`** uses none of the slots, shares and rules below. Its accounts are in [section 9](#9-the-accounts-of-a-goal-started-with-hx).

## 1. Multi-account subscription pools (D65)

### 1.1 Motivation and honest terms-of-service note

The founding design assumed one flat-rate subscription per vendor (`claude`, `codex`, `agy`). Owners running an always-on harness often hold more than one legitimate subscription seat or want to cap how much of a shared personal subscription the swarm may consume (for example, letting the swarm use at most 40 % of a primary work seat while dedicating 85 % of a secondary seat).

**Honest vendor-ToS boundary:**

- Every slot spawns the vendor's **official, unmodified CLI binary** directly against an isolated local profile directory (`profile_dir`) provisioned and signed in by the owner.
- **Zero API keys, zero token extraction, zero proxy/wrapper clients, and zero identity spoofing** (D30). No credential, API key, bearer token, or sign-in secret is ever stored in `events.jsonl`, `view.sqlite`, or slot metadata.
- **Vendor terms:** the harness never claims that any vendor's terms of service permit round-the-clock automation or multiple seats under one person. Two of the three vendors leave automated subscription use unspecified ([10-risks-and-terms.md](10-risks-and-terms.md)), and each vendor enforces its own seat and account rules. The owner is solely responsible for ensuring every configured slot complies with the vendor's current terms and for attesting each slot individually before live use.

### 1.2 Slot definition (`ProviderSlot`)

A provider slot is a named execution capacity unit bound to one vendor CLI:

| Field | Type | Rules |
|---|---|---|
| `slot_id` | string | unique identifier matching `[a-z0-9:_-]{1,40}`, e.g. `claude:1`, `claude:2`, `codex:main`, `agy:main` |
| `vendor` | string | one of `claude`, `codex`, `agy` |
| `family` | string | canonical model family derived from `vendor` (`claude` -> `claude`, `codex` -> `gpt`, `agy` -> `gemini`) |
| `model` | optional string | optional pinned model label passed to the vendor CLI (validated against secret patterns; max 120 chars) |
| `profile_dir` | optional string | optional isolated local home/config directory for that slot's CLI sign-in; kept local and never exported or committed |
| `share_pct` | float | `0.0..=100.0` (PROPOSED default: `85.0`). The harness caps swarm usage of the slot at `share_pct / 100.0`, leaving an effective reserve of `1.0 - share_pct / 100.0` (default `0.15`, matching D32's 15 % end-of-window reserve with `q = 0.2, b = 0.05`). Setting `share_pct = 0.0` stops new legs on the slot without deleting it |
| `enabled` | bool | `true` by default; `false` disables dispatch to the slot |
| `max_concurrent` | integer (`u32`) | `>= 1` (PROPOSED default: `1`); hard ceiling on simultaneous legs/subagents running on this slot (D34) |

**Validation (fail-closed):**

- Any `slot_id` outside `[a-z0-9:_-]{1,40}`, unknown `vendor`, mismatched `family`, non-finite or out-of-range `share_pct`, `max_concurrent == 0`, or metadata containing API-key/secret patterns (`sk-`, `sk-ant-`, `AIza`, `*_API_KEY`, `Bearer `, `token=`, etc.) is rejected before writing to the ledger.

### 1.3 Default single-slot fallback

When no slots are configured in the ledger (or after all configured slots are removed), the effective pool falls back cleanly to three default slots:

| `slot_id` | `vendor` | `family` | `share_pct` | `enabled` | `max_concurrent` |
|---|---|---|---|---|---|
| `claude:default` | `claude` | `claude` | `85.0` | `true` | `1` |
| `codex:default` | `codex` | `gpt` | `85.0` | `true` | `1` |
| `agy:default` | `agy` | `gemini` | `85.0` | `true` | `1` |

This preserves 100 % backward compatibility with M0–M6 deployments that never configure explicit slots.

### 1.4 Per-slot attestation

Every configured slot carries its own attestations via `hx attest <slot_id> <subject> <value>` (`overflow`, `training_switch`, `clearance`, `plan_tier`, `account_verified`), stored under `attest:<slot_id>:<subject>` via the existing `attest.recorded` event:

- **Default slots (`<vendor>:default`):** read `attest:<slot_id>:<subject>` first and fall back to vendor-level `attest:<vendor>:<subject>` for backward compatibility.
- **Explicit named slots (e.g. `claude:2`):** **fail closed**. A non-default slot MUST have its own `attest:<slot_id>:overflow = off` before any leg starts on it, and defaults to `open`-only clearance until `attest:<slot_id>:training_switch = off` and `attest:<slot_id>:clearance = private` are recorded. Never silently inherit another account's billing or privacy attestation.

## 2. Fleet resource dial and usage-driven smart routing (D66)

### 2.1 Fleet resource dial (`FleetResourceConfig`)

The owner controls overall fleet parallelism and routing behavior with one small control record:

| Field | Type | Default | Meaning |
|---|---|---|---|
| `max_total_legs` | `u32` (`>= 1`) | `3` | Hard ceiling on total concurrent legs across all slots combined |
| `auto_balance` | `bool` | `true` | When `true`, usage-driven smart routing selects among eligible slots automatically |

### 2.2 Explicit task-type overrides (`RoutingRule`)

While usage-driven auto-balance is the default, the owner (or an owner-accepted strategist proposal under D67) may define explicit task-type routing overrides:

| Field | Type | Rules |
|---|---|---|
| `rule_id` | string | unique identifier matching `[a-z0-9:_-]{1,40}`, e.g. `rr1`, `build-claude` |
| `goal` | optional string | scope to one goal ID, or `null` for all goals |
| `question_kind` | string | `*` or a valid question kind (`account`, `build`, `lift`, `combine`, `measure-design`, `judge-build`, `break`) |
| `tag` | optional string | optional task/workstream tag (`[a-z0-9._:-]{1,64}`) |
| `preferred_slot` | optional string | target a specific `slot_id` |
| `preferred_family` | optional string | target a model family (`claude`, `gpt`, `gemini`) |
| `preferred_model` | optional string | target a specific slot model label |
| `fallback` | enum | `auto` (default: fall back to usage-driven auto-balance if no matching slot is eligible) or `wait` (return `WaitingForPreferred` rather than dispatching to a non-preferred slot) |
| `enabled` | bool | `true` to participate in matching |
| `note` | optional string | short human rationale (secret-checked) |

At least one of `preferred_slot`, `preferred_family`, or `preferred_model` must be set.

### 2.3 Hard constraints (never violated)

Before any rule is evaluated or any score is computed, every slot candidate (`SlotRuntimeState`) is filtered against eight non-negotiable hard constraints. A slot failing any constraint is rejected with a deterministic reason code and **cannot** be chosen by either an explicit rule or auto-balance:

1. `disabled`: `slot.enabled == false`.
2. `share_zero`: `!slot.share_pct.is_finite() || slot.share_pct <= 0.0`.
3. `overflow_not_attested_off`: `!attested_overflow_off` (D30).
4. `clearance`: the slot's clearance does not permit `(required_class, sealed_to)` (D35, D36). A `private`-cleared slot may see records sealed to its own family; an `open`-only slot sees no `private` or `sealed` records; a `sealed` task with no `sealed_to` fails closed.
5. `throttled_or_closed`: the slot is currently `paced`, `closed`, `quarantined`, or `disabled` (D33).
6. `concurrency_limit`: `active_legs >= slot.max_concurrent` (D34).
7. `excluded_family`: `slot.family` is listed in `excluded_families` (e.g., D48 grader/attacker separation or D16 family rotation).
8. `quota_unknown` / `share_exhausted`: `used_fraction` is non-finite/negative, or `used_fraction >= slot.share_pct / 100.0`.

### 2.4 Rule specificity and D62 unsteered-lane exemption

- **D62 exemption:** if `req.unsteered == true`, **all explicit routing rules are skipped**. An unsteered exploratory lane is never steered onto a preferred slot or paused in `WaitingForPreferred` by a strategist or task override; it always selects via usage-driven auto-balance across all hard-constraint-eligible slots.
- **Specificity precedence** (when `!req.unsteered`): among enabled rules matching `(goal, question_kind, tag)`, specificity is ranked strictly by:

  ```text
  specificity = (goal.is_some() ? 4 : 0)
              + (question_kind != "*" ? 2 : 0)
              + (tag.is_some() ? 1 : 0)
  ```

  Therefore: `goal + kind + tag (7) > goal + kind (6) > goal + * + tag (5) > goal + * (4) > kind + tag (3) > kind (2) > * + tag (1) > * (0)`. Ties are broken deterministically by `rule_id` ascending.
- If the winning rule has one or more eligible candidates matching all its non-null preferences (`preferred_slot`, `preferred_family`, `preferred_model`), the router picks the highest-scoring matching candidate (`RouteDecisionMode::ExplicitRule`).
- If no eligible candidate matches the winning rule:
  - `fallback == RouteFallback::Wait` -> returns `RouteDecisionMode::WaitingForPreferred` with `selected_slot: None`.
  - `fallback == RouteFallback::Auto` -> falls through to usage-driven auto-balance across all eligible slots.

### 2.5 Pure deterministic auto-balance scoring

The router `select_slot_for_task` is a **pure function** (no clock read, no I/O, no RNG, no model calls). Each eligible slot is scored as:

```text
share_cap             = clamp(slot.share_pct / 100.0, 0.0, 1.0)
remaining_share_ratio = clamp((share_cap - used_fraction) / share_cap, 0.0, 1.0)
```

When `seconds_until_reset` is known (using `window_duration_secs` or a 7-day default window `604800` s when omitted):

```text
frac_time_left      = clamp(max(seconds_until_reset, 0) / window_duration_secs, 0.0, 1.0)
reset_urgency_boost = 0.20 * (1.0 - frac_time_left)
```

Optional D27 yield multiplier (`yield_weight`, defaulting to `1.0` when absent):

```text
yield_multiplier = clamp(yield_weight, 0.5, 2.0)   // if finite and > 0.0, else 1.0
total_score      = remaining_share_ratio * (1.0 + reset_urgency_boost) * yield_multiplier
```

- **Why urgency boost is capped at +20 %:** when two slots have similar remaining headroom, the router prefers the slot whose window resets sooner so expiring subscription quota is utilized before it resets, while never forcing work onto a nearly exhausted slot over one with ample headroom.
- **Deterministic tie-break:** scores within `1e-12` tie-break by `slot_id` ascending.
- If no slot is eligible, the router returns `RouteDecisionMode::NoEligibleSlot`.

## 3. Strategist routing proposals (D67)

In `hx talk` or automated strategist sessions ([12-strategist-and-owner-loop.md](12-strategist-and-owner-loop.md)), the strategist may observe that one slot or model family consistently yields stronger results on a given question kind and propose a routing rule:

- `ProposalAction` (aliased as `ProposalKind`) gains variant `Route` (`"route"`).
- **Always staged for owner confirmation:** even when a goal's strategist mode is `file`, a `route` proposal is **never** applied silently. `stage_or_file_proposal` always stages `action = "route"` as `ProposalOutcome::Staged` in the `proposal` table (`state = "staged"`).
- **Validation at staging time:**
  - `target_unsteered == true` is refused immediately with `unsteered_lane` (D62).
  - Non-empty `method` or `instructions` prose is refused with `method_prose_forbidden` (D61).
  - The embedded routing specification (`question_kind`, `preferred_slot`/`preferred_family`/`preferred_model`, `fallback`, optional `tag`, optional `note`) is validated with the exact same `RoutingRule` validator as owner-authored rules.
  - Any cited `sources` pass the strategist visibility wall (D64).
- **Owner acceptance (`hx proposal accept <id>`):**
  - Strictly `by == "owner"`.
  - Allocates a deterministic `rule_id` (`rr1`, `rr2`, ... via `ledger.next_id("rr")`, or honors an explicit valid `rule_id` in the payload).
  - Persists the resulting `RoutingRule` scoped to the proposal's `goal` via `upsert_routing_rule` (`control.changed`, key `routing_rule:<rule_id>`).
  - Records `rule_id` on `AcceptedProposal` and transitions the proposal to `state = "accepted"`.
  - Unsteered lanes remain exempt from the new rule automatically via D62/D66.

## 4. First-class Linux VPS sandbox and service units (D68)

The owner's primary deployment target is an always-on Linux VPS alongside macOS development machines (Q4).

### 4.1 Stage and leg sandboxing on Linux (`bwrap`)

To uphold D2 (zone isolation) and D58 (judge stages written by legs run without network, ledger, audit, or credential access) on Linux hosts without requiring macOS Seatbelt:

| Platform | Mechanism | Guarantees |
|---|---|---|
| macOS | Seatbelt (`sandbox-exec` profile) | default-deny network; read-only base paths; write access restricted to the stage/clone working directory |
| Linux | Bubblewrap (`bwrap`) | `--unshare-net` (no network namespace), `--die-with-parent`, read-only bind mounts for system binaries/libraries (`--ro-bind`), writable bind mount restricted solely to the stage work directory, tmpfs `/tmp`, no bind of `$HX_HOME/ledger`, `$HX_HOME/audit`, or `$HX_HOME/secrets` |

- `hx doctor` probes `bwrap` availability and user-namespace support on Linux (`sandbox-exec` on macOS) and reports clearly if the host cannot isolate untrusted judge stages.
- On hosts where sandboxing is unavailable, untrusted leg-authored judge stages fail closed unless the owner explicitly runs an offline test harness on trusted toy packs.

### 4.2 Service unit export (`hx service print`)

To run the supervisor and external heartbeat checker cleanly on Linux or macOS without hand-writing daemon boilerplate:

- `hx service print --systemd [--hx-bin PATH] [--pack-dir PATH] [--work-dir PATH] [--user NAME] [--restart-sec N]` prints a ready-to-install hardened `systemd` service unit (restarts on failure, `NoNewPrivileges=yes`, `PrivateTmp=yes`, clean `STOP`-file compatible shutdown, zero API-key environment variables).
- `hx service print --launchd [--hx-bin PATH] [--pack-dir PATH] [--work-dir PATH]` prints a macOS `launchd` `.plist` file for the supervisor.
- `hx service print` is strictly read-only: it prints unit files to stdout and never installs, enables, or modifies system service managers without the owner.

## 5. Ledger persistence (zero breaking schema change)

All D65–D67 configuration persists through the existing append-only `events.jsonl` and `state` table using `control.changed` (preserving SQLite `SCHEMA_VERSION = "3"`):

| Event | Key in `state` table | Payload |
|---|---|---|
| `control.changed` (`by: "owner"`) | `slot:<slot_id>` | `{"control": "slot:<slot_id>", "removed": false, "slot": <ProviderSlot>}` (or `"removed": true` on deletion) |
| `control.changed` (`by: "owner"`) | `routing_rule:<rule_id>` | `{"control": "routing_rule:<rule_id>", "removed": false, "rule_id": "<rule_id>", "rule": <RoutingRule>}` (or `"removed": true`) |
| `control.changed` (`by: "owner"`) | `fleet:config` | `{"control": "fleet:config", "config": <FleetResourceConfig>}` |
| `attest.recorded` (`by: "owner"`) | `attest:<slot_id>:<subject>` | existing `attest.recorded` schema with `provider = "<slot_id>"` |
| `proposal.changed` | `proposal` table (`action = 'route'`) | existing `proposal` table with `CHECK (action IN ('ask','pin','drop','reopen','route'))` |

Rebuilding `view.sqlite` from `events.jsonl` reproduces every slot, routing rule, fleet config, per-slot attestation, and `route` proposal identically.

## 6. Owner CLI surface (PROPOSED)

Commands added on top of [09-owner-controls.md](09-owner-controls.md):

| Command | Effect |
|---|---|
| `hx slot list` | lists configured slots (or default fallback slots) with `share_pct`, reserve, `enabled`, `max_concurrent`, and attestation status |
| `hx slot add <slot_id> --vendor claude\|codex\|agy [--model M] [--profile-dir DIR] [--share PCT] [--max-concurrent N] [--disabled]` | adds or updates a `ProviderSlot` |
| `hx slot share <slot_id> <pct>` | updates `share_pct` (`0..=100`) for a slot |
| `hx slot enable\|disable <slot_id>` | toggles `enabled` for a slot |
| `hx slot remove <slot_id>` | marks a configured slot removed |
| `hx route list` | lists active `RoutingRule` overrides |
| `hx route set --kind KIND [--id RULE_ID] [--goal G] [--tag T] [--slot S] [--family F] [--model M] [--fallback auto\|wait] [--note TEXT]` | adds or updates a `RoutingRule` |
| `hx route clear <rule_id>` | marks a routing rule removed |
| `hx route explain --kind KIND [--goal G] [--tag T] [--class open\|private] [--unsteered]` | dry-runs `select_slot_for_task` and prints candidate score breakdowns |
| `hx fleet [--max-legs N] [--auto-balance true\|false]` | inspects or adjusts `FleetResourceConfig` |
| `hx service print --systemd\|--launchd [--hx-bin PATH] [--pack-dir PATH] [--work-dir PATH] [--user NAME] [--restart-sec N]` | prints `systemd` or `launchd` unit templates |

## 7. What this does not solve

- **Vendor policy changes:** vendors may change seat terms, quota windows, or concurrency limits at any time. Per-slot attestations and `hx doctor` surface changes early, but cannot guarantee vendor permission.
- **Unprivileged container environments without user namespaces:** some restricted VPS kernels disable unprivileged `bwrap` user namespaces (`kernel.unprivileged_userns_clone=0`). `hx doctor` detects this and advises enabling user namespaces or using an isolated OS user/VM (D2).
- **Optimal cross-slot token forecasting:** the urgency boost assumes linear value of remaining quota before reset; actual per-leg quota cost varies by workload and continues to be tracked empirically by the quota ledger ([07-quota.md](07-quota.md)).

## 8. Decisions index

| Decision | Where |
|---|---|
| D65, multi-account subscription pools, `%` share allocation, per-slot attestation | section 1 |
| D66, fleet resource dial, usage-driven auto-routing, explicit rules, D62 exemption | section 2 |
| D67, strategist `route` proposals (always owner-confirmed) | section 3 |
| D68, Linux `bwrap` sandbox and `systemd`/`launchd` service unit export | section 4 |

## 9. The accounts of a goal started with `hx`

This departs from D65 for the personal alpha (decision of 2026-12-25). The owner wants one pool of accounts, used evenly and to the full, that is connected once. Which of them serve can change at any time. So there are no slots in the ledger, no shares, no clearance per slot, and a sign-in instead of four attestations. The code is `hx-adapters/src/accounts.rs`.

| File | Content |
|---|---|
| `accounts/<id>/` | the tool's own folder. `<id>` is `claude-1`, `codex-1`, `agy-1` |
| `keeper.json` | who the owner wants as the keeper, and when they said it |
| `accounts/<id>.json` | the vendor, whether it is signed in and since when, whether it is the sign-in of this Mac (`already_here`), whether hx may use it (`selected`), whether what runs on it has to end (`stop`), and its limits. Several goals change it: each reads it, changes it and writes it under the lock of `accounts/.lock`, which is held only for that |

- **Connecting.** Signing in is the owner's yes to the account being used. The line above the accounts asks them to switch off paid extra usage first. Then the tool's own login command (`claude auth login`, `codex login`, `agy login`) runs in the owner's terminal, in the account's folder. hx never sees the sign-in. Afterwards the tool is asked for its status, exit code first. For Codex, `config.toml` keeps the sign-in in the account's folder.
- **The sign-in of this Mac.** An account may be the one that the tool has here anyway, taken without a new sign-in. When the window opens, each installed tool without such an account is asked for its status, and one that is signed in is noted, not selected: nothing uses it before the owner selects it. hx then sets no account variable at all. A first start needs no sign-in that way. The tool's own use by the owner and the sessions of hx share its allowance.
- **Whose it is.** The tool says the address: `claude auth status --json`, `account/read` of the app server of `codex`, `agy login --status`. The window shows it and hx writes it nowhere. What is used is asked as before a session, also of an account that is not selected; no model is called.
- **Selecting.** The owner can change it at any time, also during work, and it counts for every goal. An account that is selected serves from the next start on. On one that is not selected nothing starts. What runs on it finishes, or, when the owner says so, ends at once in every goal: the work is kept, the task is open again and goes on with another account, and a keeper is started again with the same reasons. A task that names an account that is not selected waits, as for one that is signed out, and a new one that names it is refused.
- **The owner's keeper.** They can choose the account or the vendor, the model and the effort, for every goal. It counts from the next session of the keeper on. A keeper can still name another one ([12](12-strategist-and-owner-loop.md), section 15.3): what was said later counts. While it cannot be used, any other account serves. After a failure it is tried again when its rest is over: only the owner takes it back.
- **Paid usage** is read from the vendor, before a start and after a session ([06](06-adapters.md#114-the-limits-and-paid-usage)). An account with it is not started.
- **The choice.** Signed in and not closed for the model; then the fewest running sessions of this goal; then the lowest used part; then the one that has rested longest. The used part is that of the fullest window, and 0 when it is unknown or its reset has passed. An account takes any number of sessions at once ([07](07-quota.md), section 13).
- **What a task or the keeper can name** is `claude`, `codex`, `agy` or one account (`claude-2`), with `/NAME` for a model and `@EFFORT` after it, such as `claude/NAME@high`. hx knows no names of models or efforts: it hands on what is said, and for the owner's screen it asks the tool (`initialize` of `claude`, `model/list` of the app server of `codex`, `agy models`; no model call). If no account is open for it, that task waits and others go on; the keeper is served by another one.
- **After a session.** A limit closes the pair of account and model, as named, until the reset. Without a time, and after a throttle or a failure, it is closed for 10 minutes (PROPOSED). A failure with a named effort closes only the pair of model and effort: the tool may not know it. A lost sign-in is only cleared by a finished sign-in of the owner, because a status command may still say "signed in". A session that began before that sign-in does not sign the account out again.
