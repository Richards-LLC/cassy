### Fixed — Factory

- **Codex's config no longer keeps a trust entry for every worker** — Was:
  each Codex worker launch added its worktree to `[projects]` in the Codex
  `config.toml` and nothing removed it, so one shared config held 1,800
  entries (1,674 for worktrees) at 480 KB, and Codex parsed all of it on every
  launch. Now: removing a worktree drops its entry from the default Codex home
  and every configured Codex account, each on its own, so one unreadable
  config no longer stops the others. Each Codex launch also drops entries for
  Cassy worktrees (`.cas/worktrees/...`) that no longer exist. Only the exact
  two lines of a table holding just `trust_level = "trusted"` are cut, and
  every other byte of the file is kept; other projects, including ones on an
  unmounted volume, and entries with another trust level, extra keys or
  comments are kept.
