### Fixed — Factory

- **Agent `gh` cache covers workflow-filtered lists and `--exit-status` views** — Was: `gh run list --workflow ci.yml` and `gh run view N --exit-status` skipped the shared conditional cache, so every poll spent GitHub quota. Now: both are answered from it like the other `gh run` reads, an unchanged poll is a free 304, and `--exit-status` keeps the exit code `gh` gave. A workflow named by display name rather than file name or id still runs the real `gh`.
