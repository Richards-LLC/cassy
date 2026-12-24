### Fixed — Factory

- **Mid-repair worker shutdown keeps pending deliveries out of an Open deadlock** — Was:
  shutting down a worker that was repairing a task with an unmerged parked delivery
  reset the task to `open` and cleared its assignee, while the spawn guard still refused
  new workers and store-level `request_changes` rejected `open` tasks. Now: shutdown
  orphan recovery and task-binding release keep tasks with a pending delivery in
  `awaiting_merge` with their assignee, branch, tip, and worktree intact, so
  `request_changes` and replacement spawns proceed cleanly while ordinary tasks without
  pending deliveries still return to `open` and the ready queue.
