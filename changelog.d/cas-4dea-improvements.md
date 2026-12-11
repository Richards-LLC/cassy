### Fixed — Production QA

- **A walked candidate behind main refuses when main changed the journey registry** — Was: `batch_receipt` and `cas qa ledger check` recorded a walk as carried when main's missing commits touched only `docs/qa/journeys.yaml`, so a journey or step main had added or changed shipped without being walked. Now: a change to the registry or its family files in those commits refuses with `PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED` and names the file in `drifted_paths`, as a rendered path does.
