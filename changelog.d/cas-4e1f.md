### Fixed — Release

- **Release completion accepts releases published from main** — Was: `scripts/release-completion.py` refused a successful Release run on `main`, and a binary prebuilt from the release PR. Now: it accepts a run GitHub lists for the release workflow at the landed commit, and a build whose tree equals the landed tree; any other workflow, commit or build still fails.
