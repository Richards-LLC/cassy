### Fixed — Factory

- **Batch QA checks the commit that close ships** — Was: after a task moved to another worker, batch QA could still read the first worker's branch while close read the new one. Now: both read the same tip.
- **An indentation-only change is a different patch** — Was: a rewritten branch that changed only whitespace passed as the parked delivery, even in Python or YAML. Now: it counts as new work, as the approval check already treated it.
- **A hold ends when the delivery is re-parked** — Was: the status line kept showing "held" for a delivery parked again at a new commit, while the progress watchdog chased it. Now: both use the same hold.
- **An epic with a batched child keeps its pre-close lint** — Was: a child recorded only by its integration batch or parked branch let the epic close as operations-only. Now: that child counts as a delivery everywhere.
