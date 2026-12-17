### Antigravity keeps its git watcher in Cassy repos

Cassy no longer turns on `extensions.worktreeConfig` to scope a worker's commit and push guard. The guard's `core.hooksPath` now lives in the worktree's private git dir and is pulled in by an `includeIf "gitdir:"` entry, so Antigravity (go-git) opens the repo and starts its git event watcher. The next worker install turns the extension off in repos where Cassy's guard was its only use, keeping the guard of every running worker.
