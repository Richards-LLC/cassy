### Fixed — Releases

- **Slack drafts stay out of Git** — Was: `scripts/release.sh --notes` committed
  the Slack draft to the release PR. Now: it checks and fills the draft in place,
  by default at `~/.cas/artifacts/release/v<version>-slack.md`, and commits none.
- **A release PR waits for its checks** — Was: without a merge queue the release
  PR merged before its own Fast Validation finished. Now: it merges only after
  Fast Validation passes on that exact commit.
