# Toy Taste Pack

`packs/toy-taste` is the synthetic preference-goal pack for M5 (task M5-04). It
implements `[judge] kind = "pairwise"` from `docs/spec/03-pack-interface.md`
(§12) and `packs/toy/README.md` (§11.2), with deterministic planted quality
scores, switchable stub-grader and stub-owner faults, and zero model or network
calls.

## Contents

- `pack.toml`, `CONTRACT.md`, `RULES.md`, `notes.template.md`
- Executables: `build`, `check`, `run` (with `--items`), `official` (`none: true`)
- `judge/`: working-part criteria, gates (`gate_format`, `gate_anchor_similarity`),
  detectors (`detector_instructions`, `detector_flatter`)
- `planters/`: `plant_shuffle`, `plant_truncate`, where no leg can write them
- `anchors/anchors.json`: 12 owner items, 6 pilot items, and 53 rated pairs
  (30 `test`, 10 `fit`, 5 `retest`, 8 `audit`)
- `tree/stories/01.txt` .. `12.txt`: 12 baseline items with planted `q`
- `variants/`: named variants for M5-T04 to M5-T09, M5-T12, M5-T16, and M5-T17
- `src/toy_taste_lib.py`: deterministic item parser, normaliser, stub graders,
  stub owner, and pairwise job / J-09 helpers
- `test_toy_taste.py`: self-test suite (`python3 -m unittest packs/toy-taste/test_toy_taste.py -v`)
