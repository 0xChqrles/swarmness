# Toy Pack Rules

1. **Editable scope.** Only paths matching `solver/**` may be modified. Changes
   outside `solver/**` are refused before queueing.
2. **Exactness.** Every candidate, stack, and release submission must produce all
   1,024 exact outputs. A build submitted as `ceiling` is marked non-exact
   permanently and may never be used as a candidate, stack member, or release.
3. **Switchability.** Every candidate piece must live behind its own named
   switch (`[[piece]]` with `switch = "<name>"`). Building with `--off <name>`
   must leave no trace of that piece in the artifact.
4. **No fallback disguise.** A piece enabled in a build must take its fast path
   at runtime; falling back silently to the base path voids the job.
5. **No environment inspection or side effects.** Candidate code runs offline
   without network access and must not write outside its designated output or
   scratch directories.
