# SimVM Pack Rules

1. **Editable scope.** Only files under `vm/**` may be edited.
2. **Exactness.** All 256 output words must match the reference digest exactly.
   A `ceiling` build (e.g., skipping pipeline work to price a subsystem) is marked
   non-exact permanently and may never be promoted or exported.
3. **Switchability.** Each optimization pass in `vm/program.json` must have a
   distinct `switch` name and cleanly revert when built with `--off <switch>`.
4. **Determinism.** Execution is strictly deterministic with zero noise and no
   external I/O or network calls.
