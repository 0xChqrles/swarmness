# Specification index

This file lists the specification files in reading order and says which to read for which part. The specs elaborate the [founding issue](../FOUNDING_ISSUE.md), mainly sections 4 to 12, with the sources and interface details of [EVIDENCE.md](../EVIDENCE.md). They do not redesign it: where a spec and the founding issue disagree, the issue wins and the spec is corrected.

Amended by D42 to D58 (any-goal judges). [11-goals-and-judges.md](11-goals-and-judges.md) elaborates decisions taken after the founding issue, which is a historical record and is not edited. Where those decisions extend or narrow the issue, [decisions.md](../decisions.md#any-goal-d42-to-d58) says so, and on those points the decisions win. Each spec the amendment touches carries a line "Amended by D<n> (any-goal judges)" where the change starts.

Amended by D59 to D64 (strategic partner and owner loop). [12-strategist-and-owner-loop.md](12-strategist-and-owner-loop.md) elaborates decisions taken for open-ended multi-workstream goals and direct owner interaction without putting a model manager inside the execution loop. Where they narrow the issue, [decisions.md](../decisions.md#strategic-partner-and-owner-loop-d59-to-d64) says so. Each touched spec carries "Amended by D<n> (strategic partner and owner loop)".

Amended by D65 to D68 (multi-account pools, smart routing, and Linux VPS operations). [13-account-pools-and-routing.md](13-account-pools-and-routing.md) elaborates named subscription slots with per-slot `%` quota allocation, pure deterministic usage-driven smart routing, owner-confirmed strategist `route` proposals, and Linux `bwrap`/`systemd` support. Each touched spec carries "Amended by D<n> (account pools and routing)".

## Reading order

| File | What it specifies | Founding issue |
|---|---|---|
| [00-overview.md](00-overview.md) | what the harness is, its goals and non-goals, the parts at a glance | 1 to 3 |
| [01-architecture.md](01-architecture.md) | the three zones, the supervisor, the parts and the channels between them | 5 (D1 to D6) |
| [02-data-model.md](02-data-model.md) | the event log, the blob store, the SQLite view, every record, the messages of the file drop, the files a leg leaves | 6 (D7 to D11) |
| [03-pack-interface.md](03-pack-interface.md) | `pack.toml`, the four executables, what a pack must declare | 5 (D6) |
| [04-measuring-service.md](04-measuring-service.md) | queue, lock, job shape, error bar, the judge's verdict rule, calibration | 8 (D20 to D25) |
| [05-work-lifecycle.md](05-work-lifecycle.md) | questions, prices, closures, legs, briefs, stacks, the scheduling rules | 7 and 9 (D12 to D19, D26 to D29) |
| [06-adapters.md](06-adapters.md) | the adapter operations, what is known of each vendor tool, the stub tool | 9 and 10 (D30, D31, D33, D34) |
| [07-quota.md](07-quota.md) | quota sampling, pacing, failure classes, waiting | 10 (D32, D33) |
| [08-privacy-and-release.md](08-privacy-and-release.md) | classes, clearance, export, the chance to pass, the release rule and its states | 11 (D35 to D41) |
| [09-owner-controls.md](09-owner-controls.md) | the `hx` commands, lease, stop, alerts, heartbeat, morning view | 12 |
| [10-risks-and-terms.md](10-risks-and-terms.md) | risks and responses; what the vendors' terms say and leave unsaid | 4.2 and 16 |
| [11-goals-and-judges.md](11-goals-and-judges.md) | the goal charter, the measurement plan, the kinds of judge, a judge's own tests, the lock, origins, goals of taste, goals in the world, the actuator | none: decisions D42 to D58 |
| [12-strategist-and-owner-loop.md](12-strategist-and-owner-loop.md) | the optional owner-side strategist, proposals, unsteered exploratory lane, team feed and direct 1-on-1 leg debriefs | none: decisions D59 to D64 |
| [13-account-pools-and-routing.md](13-account-pools-and-routing.md) | multi-account subscription pools, per-slot `%` quota share, usage-driven smart routing, strategist `route` proposals, Linux `bwrap` sandbox and `systemd`/`launchd` service units | none: decisions D65 to D68 |
| [open-questions.md](open-questions.md) | what is undecided or to verify, what it blocks, the default meanwhile | 17; EVIDENCE.md 6 |

Beside the specs: [decisions](../decisions.md), [glossary](../glossary.md), [experiments](../experiments.md) and [milestones](../milestones/README.md).

## If you are building X, read Y

Read [00-overview.md](00-overview.md) and [01-architecture.md](01-architecture.md) first in every case.

| Building | Read | Then check |
|---|---|---|
| the judge | [04](04-measuring-service.md) | EVIDENCE.md 3 for the figures its simulation should come close to |
| the queue, the lock, pinned binaries | [04](04-measuring-service.md), [03](03-pack-interface.md) | [02](02-data-model.md) for `job` and `trial` |
| the ledger and its rebuild | [02](02-data-model.md) | [glossary](../glossary.md) for names |
| the toy pack, or any other pack | [03](03-pack-interface.md), [packs/toy](../../packs/toy/README.md) | [04](04-measuring-service.md) for the job shape |
| fixtures and their loader | [fixtures](../../fixtures/README.md), [02](02-data-model.md) | [08](08-privacy-and-release.md) for what may be public |
| `hx measure` | [04](04-measuring-service.md), [09](09-owner-controls.md) | [03](03-pack-interface.md) |
| the calibration panel, `hx chance` | [04](04-measuring-service.md), [08](08-privacy-and-release.md) | [02](02-data-model.md) for `calibration` |
| `hx doctor` | [M0](../milestones/M0.md), [06](06-adapters.md) | [07](07-quota.md), [open questions](open-questions.md) |
| the file drop and `./ask` | [02](02-data-model.md#8-the-file-drop), [01](01-architecture.md) | EVIDENCE.md 11.2, the shapes it extends |
| the runner: legs, parking, takeover | [05](05-work-lifecycle.md), [06](06-adapters.md) | [07](07-quota.md) |
| the scheduler | [05](05-work-lifecycle.md) | [07](07-quota.md) for pace, [08](08-privacy-and-release.md) for clearance |
| the brief compiler and templates | [05](05-work-lifecycle.md), [02](02-data-model.md) | [08](08-privacy-and-release.md): a brief never exceeds the vendor's clearance |
| the stub tool that replays vendor streams | [06](06-adapters.md), [fixtures](../../fixtures/README.md) | [07](07-quota.md) |
| an adapter for a vendor tool | [06](06-adapters.md), [07](07-quota.md) | EVIDENCE.md 4 and 5 |
| pacing and waiting | [07](07-quota.md) | EVIDENCE.md 5, the first-night table |
| lease, stop, alerts, heartbeat, `hx status` | [09](09-owner-controls.md) | [07](07-quota.md) |
| the watcher and lifts | [05](05-work-lifecycle.md), [08](08-privacy-and-release.md) | [03](03-pack-interface.md) for `official` |
| the export filter and the release controller | [08](08-privacy-and-release.md) | [09](09-owner-controls.md) for `hx approve` |
| the experiments of M4 | [experiments](../experiments.md) | [04](04-measuring-service.md) |
| a charter, `hx goal` | [11](11-goals-and-judges.md), [09](09-owner-controls.md) | [07](07-quota.md) for the checks before a leg starts |
| a kind of judge, the suite, the audit | [11](11-goals-and-judges.md), [04](04-measuring-service.md) | [02](02-data-model.md#12-records-of-goals-and-judges) for the records |
| the three templates about a judge | [05](05-work-lifecycle.md#10-questions-about-the-judge), [11](11-goals-and-judges.md) | [02](02-data-model.md) |
| grading sessions, `hx rate` | [11](11-goals-and-judges.md), [05](05-work-lifecycle.md) | [08](08-privacy-and-release.md#14-the-actuator) for what a grader may see |
| the actuator, `act` and `observe` | [11](11-goals-and-judges.md), [08](08-privacy-and-release.md#14-the-actuator) | [03](03-pack-interface.md#11-act-and-observe) |
| the toy packs of M5 | [packs/toy](../../packs/toy/README.md), [M5](../milestones/M5.md) | [fixtures](../../fixtures/README.md) |
| the strategist, `hx talk`, `hx proposal`, unsteered lane | [12](12-strategist-and-owner-loop.md), [05](05-work-lifecycle.md#11-the-strategic-tier-and-the-unsteered-lane) | [08](08-privacy-and-release.md#15-strategist-and-debrief-boundaries), [07](07-quota.md) |
| `hx feed` and `hx leg debrief` | [12](12-strategist-and-owner-loop.md), [09](09-owner-controls.md#11-strategist-feed-and-debriefs) | [02](02-data-model.md#13-records-of-the-strategic-tier) |
| account pools, `%` share dial, smart routing, `route` proposals, Linux `bwrap`/`systemd` | [13](13-account-pools-and-routing.md), [07](07-quota.md) | [09](09-owner-controls.md#12-account-pools-routing-and-service-units), [12](12-strategist-and-owner-loop.md) |

## Markers

| Marker | Meaning | What to do |
|---|---|---|
| `D1` to `D41` | a decision of the founding issue | follow it; only the owner changes it |
| `D42` to `D58` | a decision of the any-goal amendment, in [decisions.md](../decisions.md#any-goal-d42-to-d58) | follow it; only the owner changes it |
| `D59` to `D64` | a decision of the strategic-partner amendment, in [decisions.md](../decisions.md#strategic-partner-and-owner-loop-d59-to-d64) | follow it; only the owner changes it |
| `D65` to `D68` | a decision of the account-pools and Linux-VPS amendment, in [decisions.md](../decisions.md#multi-account-pools-smart-routing-and-linux-vps-operations-d65-to-d68) | follow it; only the owner changes it |
| `J-01` to `J-12` | a test of a judge's own suite; not an acceptance test of a milestone | see [11](11-goals-and-judges.md#62-the-suite) |
| `PROPOSED:` | a detail chosen by the spec's writer | change it if you have a reason, and write the change back |
| `OPEN:` | undecided | use the default in [open-questions.md](open-questions.md) if there is one, or open a decision issue |
| `VERIFY (M0):` | a fact about a tool or a plan that nobody has checked | `hx doctor` records the answer; then update the spec |
| `M0-T01`, `M0-01` | an acceptance test; a task | see [milestones](../milestones/README.md) |
| `D-01` | an `hx doctor` item, not a decision | see [M0](../milestones/M0.md) |

## Changing a spec

1. Change the spec in the same pull request as the code that needs it, or before it.
2. Say why in the commit message, and name the decision it touches.
3. If a format or a table changes, update every file that repeats it, and the fixtures.
4. If the change contradicts a decision, open a [decision issue](../../.github/ISSUE_TEMPLATE/decision.md) and wait for the owner.
