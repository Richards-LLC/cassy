### Fixed — CI

- **A fork PR no longer passes Fast Validation untested** — Was: a pull request from a fork showed the required `Fast Validation` check green in seconds with every code job skipped. Now: it fails with "fork PR: Fast Validation did not run; fork code is not run on maintainer runners, so a maintainer reviews it" unless the diff is docs-only; internal PRs, factory pushes and docs-only skips are unchanged, and fork PRs still never reach a self-hosted runner.
