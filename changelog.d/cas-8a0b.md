### Fixed — Factory

- **Merge pushes run repository pre-push tools** — Was: an approved
  `worktree_merge` could fail with G-112 because its clean push checkout had no
  installed dependencies, so a pre-push hook reported "eslint is not installed"
  even though the worker and main checkouts had it. Now: the push checkout
  links gitignored `node_modules`, `.venv` and `venv` directories, at the root
  and in workspace folders, from the delivery's live worktree, or from the
  main checkout when it has none. Only real directories inside that one
  checkout are borrowed, never links to another. Tracked files still come only
  from the pushed commit, an invalid commit is still refused, and the links are
  removed before the checkout is cleaned up.
