### Fixed — CI

<!-- ci-jobs-removed: panic-isolation-release -->

- **Weekly lanes expose incomplete coverage** — Runner shutdowns interrupted panic
  compiles before tests, and the overall run obscured individual lane outcomes.
  Weekly CI now checks the panic subset under the shipped `release-fast` profile
  with one Cargo job and extra swap. The weekly summary links each Rust shard,
  Commander journey, panic subset and advisory preflight outcome, including
  failures, cancellations and incomplete coverage.
