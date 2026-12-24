### Fixed — Factory

- **A second passing test run no longer cancels the first** — Was: after a
  worker's full suite passed, a passing run of fewer tests that shared a
  changed test deleted the full suite's receipt, so pre-merge review asked for
  the same suite again. Now: a passing run puts back the receipts it set aside
  while it ran. A failing run still withdraws every receipt covering the
  changed tests it did not prove.
