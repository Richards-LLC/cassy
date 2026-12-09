### Added — CI

- **CI fails when an idle factory gets expensive** — Was: a loop that spawned `git` per hub poll, reopened the cleanup queue every daemon tick or rescanned the Codex sessions tree on every status read shipped unnoticed and ran for days. Now: a soak test starts a real hub and factory daemon, polls them like Commander every five seconds, and fails when the idle minute exceeds its named budgets for process spawns, file writes and opens, GitHub calls or CPU.

### Fixed — Factory

- **Unchanged daemon health refreshes on a ten-second cadence** — Loop and peer-mailbox writers report state changes immediately and otherwise refresh periodically. Freshness timestamps, latency metrics and retry deadlines remain in each written snapshot. Skipped refreshes and failed writes retain pass, phase and frame windows until successful publication, preserving counts and latency peaks.

- **An unattended factory follows a corrected project pin** — Identity rechecks continue without attached viewers, while git queries for panels remain viewer-gated.

- **An idle factory stops rewriting the socket lock and rereading sessions and config every second** — Was: the factory daemon spawned two `git` processes per tick to resolve each project's origin, every session listing opened and rewrote `~/.cas/factory-sockets.lock` even for live sockets, and the hub reread every session record and project config each second to notice added or removed sessions. Now: only a socket nobody holds takes the lock, the hub rereads session names only when the sessions or ended directory changes and rereads ended-session receipts on a Commander poll only when the ended directory changes, a daemon with no client attached skips the git status and branch-label probes behind panels nobody sees, each `config.toml` is read once per version instead of on every call, and the candidate runner and worker-run reconciliation skip their passes while their queue and run directories are unchanged.

### Fixed — Cloud

- **Idle services refresh git identity once a minute** — Removed the origin URL cache whose stamp covered only the repository's own git config. The shared git probe memo now retains origin and toplevel answers for at most 60 seconds in the hub, factory and MCP server, then asks git again so included and global configuration changes take effect. Short-lived hooks retain their existing process-lifetime memo. CI before this correction measured 113 spawns and 1039 file opens per idle minute.
