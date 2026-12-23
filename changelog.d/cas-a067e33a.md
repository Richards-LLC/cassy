### Fixed — Factory

- **Push guard for workers launched at startup** — The factory now installs Git guards on both new and reused worker worktrees at startup. Workers can push to their own branch, and pushes to other branches are refused.
