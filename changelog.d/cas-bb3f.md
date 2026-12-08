### Fixed — CI

- **Journeys wait for host memory up to the job deadline** — Was: a
  Commander journeys shard gave up after 600 s of memory admission and failed
  with a missing `report.json`. Now: the shard waits up to 15 minutes (the job
  allows 30), logs how long it waited, and an expired wait reports
  `NOT STARTED: host_memory admission` with the memory figures and exit 75.
