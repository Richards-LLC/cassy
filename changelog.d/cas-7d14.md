### Added — CI audit

- **Spot runs whose label disagrees with the required checks** — Was: a run
  that read `cancelled` or `failure` because of an optional job looked red
  even when every required check passed. Now: `cas ci audit` lists those runs
  with the job that set the label, and green runs that skipped a required
  check. When GitHub does not show which checks are required, it says unknown.
