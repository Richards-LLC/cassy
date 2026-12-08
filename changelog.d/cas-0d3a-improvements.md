### Fixed — Batch QA

- **The production walk check refuses what the receipt refuses** — Was: `cas qa ledger check --task` approved a production walk ledger that recorded a FAIL cell beside its PASS rows, or that dropped its `build:` line, and the batch receipt then refused it. Now: the check returns the same refusal (`QA_BATCH_LEDGER_FAIL_CELLS`, `PRODUCTION_BATCH_QA_BUILD_MISMATCH`) before the ledger is published.
