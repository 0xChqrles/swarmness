# Toy Pack Contract

## What the program computes

Given the 1,024 inputs `toy:0` through `toy:1023` in `solver/items`, the program
produces 1,024 output values, one per line. Output `i` (`0 <= i < 1024`) must
equal the first 8 lowercase hexadecimal digits of `SHA-256("toy:<i>")`:

- `0` -> `b5b70805`
- `1` -> `684cdcbb`
- `1023` -> `f3b31d3a`

Every single output is verified by `check`, including the first, middle, and
last item. A single wrong output fails exactness.

## What the score means

The score is measured in `unit`; higher is better. The synthetic instrument
centers the baseline build at `1500.0` units and adds:

1. the build's true gain (base gain plus active non-fallback pieces and their
   interactions),
2. the local offset of the build's lineage,
3. a synthetic start-up age drift proportional to `process_age_s - start_age_s`,
4. deterministic seeded per-arm and per-run normal noise from `noise.toml`.

## Reproducibility and `--equals`

- `build` is fully deterministic: the same source tree and `--off` flags always
  produce byte-identical artifact files and an identical artifact hash.
- Turning off a switch with `build --off <switch>` removes all trace of that
  piece (and any interaction referencing it) from the built artifact.
- `check --equals <base-artifact-dir>` verifies both exactness and byte-identical
  artifact hashes between the built artifact and the base artifact.

## Code paths

- `expected_path` reported by `build` is `"fast"` when at least one piece is
  enabled, and `"base"` when no piece is enabled.
- `path` reported by `run` is `"fast"` when at least one piece is enabled and
  none falls back, and `"base"` otherwise.
