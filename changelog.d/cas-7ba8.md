### Added — CI

- **CI fails when an idle factory gets expensive** — Was: a loop that spawned `git` per hub poll, reopened the cleanup queue every daemon tick or rescanned the Codex sessions tree on every status read shipped unnoticed and ran for days. Now: a soak test starts a real hub and factory daemon, polls them like Commander every five seconds, and fails when the idle minute exceeds its named budgets for process spawns, file writes and opens, GitHub calls or CPU.

### Fixed — Factory

- **An idle factory stops rewriting the socket lock and rereading sessions and config every second** — Was: the factory daemon spawned two `git` processes per tick to resolve each project's origin, every session listing opened and rewrote `~/.cas/factory-sockets.lock` even for live sockets, and the hub reread every session record and project config each second to notice added or removed sessions. Now: only a socket nobody holds takes the lock, the hub rereads session names only when the sessions or ended directory changes and rereads ended-session receipts on a Commander poll only when the ended directory changes, a daemon with no client attached skips the git status and branch-label probes behind panels nobody sees, each `config.toml` is read once per version instead of on every call, and the candidate runner and worker-run reconciliation skip their passes while their queue and run directories are unchanged.

### Fixed — Cloud

- **Origin changes in included and global git config stay visible** — Removed the long-lived origin URL cache, whose stamp covered only the repository's own git config. Long-lived processes read origin URLs fresh through git so included and global configuration changes take effect.
- **Factory snapshots resolve unpinned identity once a minute** — Database changes caused the daemon to resolve origin and toplevel on nearly every tick: CI measured 104 spawns and 994 opens per idle minute. Snapshots now reuse the git-resolved identity for at most 60 seconds per project, while explicit project pins take effect immediately. Git still resolves global and included configuration on refresh.
