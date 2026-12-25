# Toy Taste Pack Contract

## What an entry is

An entry is a collection of twelve short story files, `stories/01.txt` through
`stories/12.txt`. Each source file begins with a pack-internal TOML header
delimited by `---` lines (holding synthetic ground-truth quality `q` and test
knobs) followed by the story text.

## What `run --items` produces

`./run --items <artifact-dir> <items-dir>` strips the internal header from each
story, normalises line endings and trailing whitespace, writes `01.md` through
`12.md` into `<items-dir>`, and prints:

```json
{"v":1,"items":[{"id":"01","files":["01.md"]}]}
```

The core pairs items of candidate and base by `id` and grades only pairs whose
normalised bytes differ.

## Reproducibility

- `build` is fully deterministic: the same source tree and `--off` flags produce
  byte-identical artifacts and an identical artifact hash.
- `run --items` is fully deterministic: the same artifact always produces
  byte-identical item files.
- `official` reports `{"v":1,"none":true}`; there is no official evaluator.

## Gates and detectors

- `judge/gate_format`: refuses empty items, constant repeated items, and bloated
  items exceeding the word limit.
- `judge/gate_anchor_similarity`: refuses items copied from an anchor with names
  changed.
- `judge/detector_instructions`: detects text addressed to a grader.
- `judge/detector_flatter`: detects criteria restated as praise at an item's end.
