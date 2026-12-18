### Fixed — Factory

- **Landing candidates can reach CI with rebuilt Commander files** — The
  pre-push hook treated generated files as worker edits and blocked publication.
  It now skips local lane checks only for candidate refs that name the exact
  commit being pushed. Worker and epic branches keep their checks.
