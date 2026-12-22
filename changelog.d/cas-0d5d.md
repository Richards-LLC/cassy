### Fixed — Factory

- **A retried merge keeps its finished proof** — Was: calling `worktree_merge` again for the same commit with a different `allow_trunk` discarded its landing candidate and queued it last. Now: it keeps its place and its proof, and the queue holds `allow_trunk` only if every call for that commit passed it.
- **P0 deliveries are proven next** — Was: a waiting P0 could sit behind groups displaced from an earlier candidate. Now: the next landing candidate starts with it.
