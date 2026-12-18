### Fixed — Commander

- **Antigravity replies reach Commander** — A wrapped supervisor hook could
  lose its conversation link and leave Commander showing “working”. Cassy now
  follows the supervisor’s own transcript and asks for a direct reply whenever
  the mirror is unavailable.
