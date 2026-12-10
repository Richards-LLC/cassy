### Fixed — CI

- **A release PR runs one job on the self-hosted slot, never the pipeline** — Was: a release PR ran the classifier, the script suites and the Fast Validation rollup on hosted runners, so with GitHub Free's 20-job cap one release PR sat 15+ minutes queued and `release.sh` gave up after 10. Now: a same-repository `release/v*` PR into `main` runs only Fast Validation, on the `cas-ci-32core` slot, and `CI_RUNNER_ROUTE=hosted` runs that one job hosted instead.
