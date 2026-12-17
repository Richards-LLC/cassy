### Fixed — Factory

- **Codex's config no longer keeps a trust entry for every worker** — Was:
  each Codex worker launch added its worktree to `[projects]` in the Codex
  `config.toml` and nothing removed it, so one shared config held 1,800
  entries (1,674 for worktrees) at 480 KB, and Codex parsed all of it on every
  launch. Now: removing a worktree drops its entry from every Codex config a
  worker of that repository used, including a worker's own `CODEX_HOME`. The
  first launch against a config also drops, once, entries for directories that
  no longer exist. Only whole tables holding just `trust_level = "trusted"` are
  removed; entries with another trust level, extra keys or comments are kept.
