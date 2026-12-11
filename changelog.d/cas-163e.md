### Fixed — Releases

- **Posted release notes land on main** — Was: filling a published release's checksums left its draft modified in main's checkout, so the next `release.sh` cut refused with "the worktree has uncommitted changes" and the posted notes never reached the repo. Now: the cut carries that modified draft into the next release commit and the checkout fast-forwards clean.
