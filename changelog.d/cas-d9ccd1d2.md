### Fixed — Factory

- **A second passing test run no longer cancels the first** — Was: after a
  worker's full suite passed, a passing run of fewer tests that shared a
  changed test deleted the full suite's receipt, so pre-merge review asked for
  the same suite again. Now: a run that proves those tests passed puts back the
  receipts it set aside, also when an exact name matches no test and its crate
  runs instead, and when a supervisor records the run. A failing or unproven run
  still withdraws every receipt covering those tests.
