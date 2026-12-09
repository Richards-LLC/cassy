### Fixed — Factory

- **A task that ends or leaves its park no longer leaves an automatic CI merge retry armed** — Was: closing, cancelling or reopening a parked task by any route but the retry's own landing left its `merge-ci-retries` record behind, so a dead factory session's record sat armed for days and could show "held, continues automatically" again if the task was parked anew. Now: the task store retires the record when the status change commits, and the retry runner drops an unclaimed record whose task is no longer awaiting merge at the recorded commit, without merging or notifying.
