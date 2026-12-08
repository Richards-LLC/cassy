### Added — CI

- **CI fails when an idle factory gets expensive** — Was: a loop that spawned `git` per hub poll, reopened the cleanup queue every daemon tick or rescanned the Codex sessions tree on every status read shipped unnoticed and ran for days. Now: a soak test starts a real hub and factory daemon, polls them like Commander every five seconds, and fails when the idle minute exceeds its named budgets for process spawns, file writes and opens, GitHub calls or CPU.

### Fixed — Factory

- **An idle factory stops spawning git, rewriting the socket lock and rereading sessions every second** — Was: the factory daemon spawned two `git` processes per tick to resolve each project's origin, every session listing opened and rewrote `~/.cas/factory-sockets.lock` even for live sockets, and the hub reread every session record and project config each second to notice added or removed sessions. Now: the origin is reread only when the project's git config changes, only a socket nobody holds takes the lock, and the hub rereads session names only when the sessions or ended directory changes.
