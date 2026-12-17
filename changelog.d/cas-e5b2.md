### Fixed — CI

- **Main pushes keep their Fast Validation result** — Was: every main push
  shared one Fast Validation group, so the next push cancelled the previous
  commit's rollup even after all its shards passed (6 of the last 25 main
  runs, including v5.2.0's tip). Now: only pull requests and factory branches
  cancel their own superseded runs; every main, tag, queue and scheduled run
  keeps its own group and reaches a result.
