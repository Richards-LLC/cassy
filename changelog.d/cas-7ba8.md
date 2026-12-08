### Added — CI

- **CI fails when an idle factory gets expensive** — Was: a loop that spawned `git` per hub poll, reopened the cleanup queue every daemon tick or rescanned the Codex sessions tree on every status read shipped unnoticed and ran for days. Now: a soak test starts a real hub and factory daemon, polls them like Commander every five seconds, and fails when the idle minute exceeds its named budgets for process spawns, file writes and opens, GitHub calls or CPU.
