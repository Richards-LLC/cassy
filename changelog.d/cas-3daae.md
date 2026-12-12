### Changed — CI

- **Archive builds come first on the self-hosted slots** — Was: suite shards
  took both soundwave slots whenever they were free, so the next `main` push
  found no slot within 15 seconds and built its archive hosted. On 2026-12-11
  that happened to 9 `main` pushes: 7 archive jobs took a median 856 s against
  238 s adopted, and 2 were cancelled at 30 minutes. Now: the shards run on the slots only while no other `main`,
  `factory/**` or opted-in merge-queue run is active, and otherwise stay
  hosted. A `main` push that still meets shards on the slots waits up to four
  minutes for one before the hosted build takes over, and its hosted archive
  job gets 29 minutes instead of 25 so that wait costs the takeover nothing.
