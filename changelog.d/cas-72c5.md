### Fixed — Factory

- **A failed merge push now gives a next step that works** — When `worktree_merge` could not push a merge, it named the unpublished merge commit as the local target branch and advised pushing that branch, which had not moved. It now names the merge as a detached candidate, shows where the local and origin branches are, and says to fix the push failure and retry `worktree_merge`.
