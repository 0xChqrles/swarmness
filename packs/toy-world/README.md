# Toy World Pack

`packs/toy-world` is the synthetic world-goal pack for M5 (task M5-13). It
implements `[judge] kind = "blocks"`, `act`, and `observe` from
`docs/spec/03-pack-interface.md` (§11–§12) and `packs/toy/README.md` (§11.3),
running entirely on a virtual clock against a local mock platform state file
with zero network calls and zero real accounts.

## Contents

- `pack.toml`, `world.toml`, `CONTRACT.md`, `RULES.md`, `notes.template.md`
- Executables: `build`, `check`, `run`, `official` (`none: true`), `act`, `observe`
- `tree/strategy/policy.toml`: baseline posting policy
- `history/past_posts.json`: 30 deterministic historical posts for null blocks
- `variants/`: `best`, `second`, `better`, `worse`, `bait`, `repeat`,
  `repeat-payload`, `late-reading`, `shifted`, `boost`, `forbidden-boost`
- `src/toy_world_lib.py`: deterministic simulator, brute-force optimum finder,
  linear relation fitter, and mock platform state/switch engine
- `test_toy_world.py`: self-test suite (`python3 -m unittest packs/toy-world/test_toy_world.py -v`)
