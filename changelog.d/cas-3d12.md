### Fixed — Factory

- **Director merge alerts honor live `worktree_merge` pipeline state** — Was:
  Director `READY TO MERGE` / `MERGE REQUIRED` idle alerts for tasks targeting
  `main` or `master` emitted manual `gh pr create` and `gh pr merge`
  instructions even after `worktree_merge` had already queued a verification
  dispatch, prepared a merge receipt, or recorded a verifier rejection. Now:
  Director snapshots load live verification dispatch and merge pipeline state,
  report it in the alert, and point to `factory action=worktree_merge` instead
  of manual PR commands.
