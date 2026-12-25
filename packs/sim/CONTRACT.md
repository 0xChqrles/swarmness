# SimVM Pack Contract

## What the program computes

The simulated machine (`SimVM`) executes a deterministic register/vector bytecode
program stored in `vm/program.json` over 256 deterministic 32-bit unsigned input
words `x[0..255]`, where:

`x[i] = ((i * 2654435761) + 17) & 0xFFFFFFFF`

For every index `0 <= i < 256`, the program must write the exact 32-bit unsigned
output:

`y[i] = ((((x[i] ^ (x[i] >> 13)) * 0x45d9f3b) & 0xFFFFFFFF) ^ ((i * 31) & 0xFFFFFFFF))`

Every single one of the 256 outputs is verified by `./check`, including index 0
and index 255. A single differing output fails exactness with exit code 1.

## What the score means

The score is deterministic throughput in `kops` (`1_000_000.0 / total_cycles`),
where `total_cycles` is the exact cycle count of executing the compiled VM
program over all 256 elements on the simulated machine. Higher is better, and
noise is strictly zero (`planned_job_error = 0.0`).

## Reproducibility and `--equals`

- `./build` is deterministic: identical `vm/program.json` and `--off` flags always
  produce byte-identical artifact directories and identical artifact hashes.
- `./build --off <switch>` removes the named optimization pass from the compiled
  bytecode.
- `./check --equals <base-artifact-dir>` verifies exactness and identical
  artifact hashes against the base build.

## Code paths

- `expected_path` is `"fast"` when at least one optimization pass is active, and
  `"base"` when no pass is active.
- `path` reported by `./run` matches the executed VM schedule (`"fast"` or `"base"`).
