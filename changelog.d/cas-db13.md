### Changed — CI

- **Start the quiet-factory soak earlier** — Nextest overlaps the full idle
  soak with the other tests in its shard and still reports the measured
  footprint in CI.
