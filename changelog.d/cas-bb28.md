### Fixed — CI

- **Weekly lanes expose incomplete coverage** — Was: runner shutdown interrupted
  the release panic compile before tests, and the overall run obscured individual
  lane outcomes. Now: that compile runs one Cargo job at a time with fat LTO
  preserved, and weekly results link each Rust shard, Commander journey, panic
  subset and advisory preflight outcome, including failures and cancellations.
