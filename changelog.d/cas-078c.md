### Fixed — Factory

- **A release branch holding main's tree records its production walk** — Was: `batch_receipt` refused a passing walk with `PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED` when the candidate held main's tree but not main's merge commit, and the check told the walker to publish `walk_` fields, so the only way through was merging main and re-walking. Now: the candidate resolves when merging main changes no tree, and a candidate that really lacks main's commits is refused with the cause and the fix: merge main into the source branch and re-walk.
