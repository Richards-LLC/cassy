### Changed — Factory

- **One completion notice per background check sequence** — Was: worker guidance let a background command detach each inner check and poll its log, so the worker was woken by both Cassy and its harness. Now: a sequence runs as plain chained checks under the harness notice, and `--detach` is for a standalone or capacity-queued check.
