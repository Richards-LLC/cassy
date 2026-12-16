### Changed — CI

- **Soundwave heavy CI slot count is a parameter** — Was: only slots 1 and 2
  could be `cas-ci-32core` heavy slots; the installer, the job lock and
  job-completed hooks, the runner isolation check and the cache pruner all
  hard-coded them, and slots 3 to 8 were light lanes only. Now:
  `HEAVY_SLOTS=N scripts/install-cassy-actions-runner.sh` makes slots 1 to N
  heavy, each with its own Cargo target, sccache directory and port (4226+N),
  rendered from one `cassy-actions-runner-heavy.service.in` template with
  floor(32 / N) Cargo jobs. The hooks, isolation check and pruner accept every
  heavy slot. Re-running the installer on an already-registered slot needs no
  token, and a light lane directory is retired when its slot becomes heavy.
