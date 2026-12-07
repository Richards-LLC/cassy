### Changed — Fixy sync and Draft items

- **`cas fixy sync` skips Done items and holds Drafts out of the queue** — Was: sync created a task for every assigned item, including finished ones, and Fixy's new Draft status was treated like To Do. Now: a Done item with no linked task creates nothing; a Draft item becomes a blocked task labelled `fixy-draft`, absent from `task ready`. When the item moves to To Do, the next sync lifts that hold, and moving it back to Draft holds an open task again. Sync never lifts a block it did not set. Workspaces without a Draft status behave as before.
