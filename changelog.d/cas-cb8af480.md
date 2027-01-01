### Removed — Releases

- **Releases no longer wait for CI** — Was: `scripts/release.sh` held the release
  PR for up to 20 minutes until its Fast Validation check passed, and
  `cas release precheck` ran the merge queue's job set on a commit. Now: the
  release PR merges as soon as its branch is pushed and its Linux build is
  dispatched, still only at the exact commit that was prepared, and
  `cas release precheck` is gone. Packaging, audits and publication are unchanged.
