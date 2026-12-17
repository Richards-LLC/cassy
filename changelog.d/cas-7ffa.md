### Fixed — Factory

- **Codex's config no longer keeps entries for removed workers** — Was: each Codex worker launch added its worktree to `[projects]` and about
  five `[hooks.state]` entries to the Codex `config.toml`, and nothing removed
  them, so one shared config reached 481 KB, mostly entries for removed
  worktrees, and Codex parsed all of it on every launch. Now: each Codex
  launch, inside the same locked write that trusts its own worktree, cuts the
  project-trust and hook-state tables of Cassy worktrees that no longer exist,
  so every Codex home Cassy writes to is cleaned by its own next launch. Only
  the exact lines of those tables are cut and every other byte is kept;
  entries for other projects, for a worktree whose repository root is gone
  (an unmounted volume or a moved repo), and entries with another trust level, other keys or
  comments are kept.
