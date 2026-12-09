### Fixed — Factory

- **A merge retry no longer waits blind behind the same delivery's running merge** — When the daemon's post-approval merge already holds the merge target lock for a delivery, a supervisor `worktree_merge` for that delivery answers at once with the holder's candidate and lock instead of staying "preparing". Merges waiting on another delivery give up after ten minutes and name the holder, and a receipt still waiting past that bound replays as wedged. Each locked pass and approved-candidate catch-up is now logged with its duration and lap number.
