### Fixed — Factory

- **Antigravity keeps its git watcher in Cassy repos** — Was: the worker commit and push guard turned on `extensions.worktreeConfig`, which go-git rejects, so every agy session logged "Unable to start git event watcher" and lost git change events. Now: the guard's `core.hooksPath` lives in the worktree's private git dir behind an `includeIf "gitdir:"` entry, and the next worker install turns the extension off where `core.hooksPath` was its only use (worker guards or the main checkout's `.githooks`), keeping every hook setting in force.
