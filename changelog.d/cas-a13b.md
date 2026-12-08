### Fixed — Merge

- **An approved parked delivery merges even when the worker kept working** — Was: `worktree_merge` refused with `G-59` when the worker's local `factory/<worker>` branch held commits or unsaved files beyond the pushed, approved tip, so a worker that carried on while parked stalled its own merge. Now: the pushed tip merges; local-only commits and unsaved files move to a `preserved/factory/<worker>-<sha>` branch, the worker's checkout switches to it, and the worker is told where its work went.
