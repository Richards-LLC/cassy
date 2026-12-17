### Fixed — Factory

- **Codex's config no longer collects a trust entry for every worker ever
  launched** — Was: each Codex worker launch added its worktree to
  `[projects]` in the Codex `config.toml` and nothing removed it, so one
  shared config held 1,800 entries (1,674 for worktrees) at 480 KB, and Codex
  parsed all of it on every launch. Now: removing a worktree drops its entry,
  and each Codex launch drops entries for directories that no longer exist.
  Entries the operator shaped (another trust level, extra keys or comments)
  are kept.
