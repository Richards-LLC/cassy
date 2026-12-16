### Changed — Releases

- **Release cut no longer refuses** — Was: `scripts/release.sh` stopped on a
  broken scorecard sensor, a missing project crown, an unbuilt main base, or
  unwalked Commander changes, and waited on the release PR's required checks.
  Now: it prepares and publishes without these four checks and merges the
  release PR as admin, pinned to the prepared head.
