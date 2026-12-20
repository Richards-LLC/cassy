### Fixed — Factory

- **Director stays quiet while a merged release is building** — A focused epic
  whose children were all closed kept firing `AssembleGatePipeline` stall wakes
  every ten minutes even while the supervisor waited on a pending epic-scoped
  `ci_completed` reminder for the release workflow. Cassy now suppresses that
  assembly wake while the matching release watch is pending and restores it
  once the reminder fires or is cancelled, leaving genuine assembly stalls,
  timed reminder coverage and unrelated actions unchanged.
