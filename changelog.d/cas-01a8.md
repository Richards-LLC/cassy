### Fixed — Factory

- **Avoid same-second landing candidate SHA collisions** — Previously,
  rebuilding a retired or failed landing candidate within the same 1-second Git
  timestamp could reproduce the retired commit SHA and inherit its stale red
  check runs. Cassy now remembers retired candidate commits and builds a
  distinct commit when a rebuild would collide.
