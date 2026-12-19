### Fixed — Factory

- **Trust enclosing repository root for linked Claude worktrees** — Was:
  `ensure_claude_project_trusted_in` only wrote `projects[<workdir>].hasTrustDialogAccepted = true`
  into `.claude.json`; when launching an isolated Claude worker in a linked git
  worktree with a fresh `CLAUDE_CONFIG_DIR`, Claude Code 2.1.351 checked trust
  against the enclosing main repository root, blocked on the interactive trust
  dialog, and timed out on the 60s `SessionStart` hook canary. Now:
  `candidate_keys` detects linked git worktrees from `workdir/.git` (`gitdir:`
  via `<gitdir>/commondir` or `<repo>/.git/worktrees/<name>` fallback), ignores
  unreadable or malformed `.git` files, and trusts both the worktree path and
  the enclosing repository root (normalized/joined and canonicalized).
