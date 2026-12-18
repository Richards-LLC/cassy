### Changed — Factory

- **Worker pushes run one lightweight CI job** — Checkpoints check formatting
  and policy on the delivery diff and keep the documentation checks. The full
  suite runs on the landing candidate. Each main run still finishes. Hosted
  archive builds wait for the heavy runner to finish or miss its 90-second
  pickup window. Release prebuilds on main run only when release inputs
  change. The unused merge queue watchdog has been removed.

<!-- ci-jobs-removed: lane.yml:full, merge-queue-watchdog.yml:cancel-stale-merge-group-runs -->
