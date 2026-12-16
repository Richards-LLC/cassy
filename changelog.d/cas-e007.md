### Changed — CI

- **Soundwave heavy CI slot count is a parameter** — Was: only slots 1 and 2
  could be `cas-ci-32core` heavy slots; the installer, the job lock and
  job-completed hooks, the runner isolation check and the cache pruner all
  hard-coded them, and slots 3 to 8 were light lanes only. Now:
  `HEAVY_SLOTS=N scripts/install-cassy-actions-runner.sh` (N from 2 to 8)
  makes slots 1 to N heavy, each with its own Cargo target, sccache directory and port (4226+N),
  rendered from one `cassy-actions-runner-heavy.service.in` template with
  floor(32 / N) Cargo jobs, which the heavy archive CI job now inherits
  instead of fixing 12. The hooks, isolation check and pruner accept every
  heavy slot. Re-running the installer on an already-registered slot needs no
  token, a light lane directory is retired when its slot becomes heavy (a
  heavy slot turns light only with `ALLOW_HEAVY_DOWNGRADE=1`), and
  `ops/install-light-lanes-5-8.sh` expects only the lanes above `HEAVY_SLOTS`.
