# `packs/sim` — Deterministic Simulated-Machine Second Pack (M4-02)

A self-contained, deterministic simulated-machine CPU benchmark pack that proves
D6 (the core knows no problem) and M4-T02 (zero core changes required).

- Editable path: `vm/**` (distinct from `packs/toy`'s `solver/**`)
- Score: deterministic `kops = 1_000_000.0 / total_cycles` (`planned_job_error = 0.0`)
- Official evaluator: none (`./official` emits `{"v":1,"none":true}`)
- Conformance: passes all 9 checks of `hx test pack packs/sim`
