### Fixed — Releases

- **A release PR with auto-merge but no merge queue is merged, not skipped** — Was: `scripts/release.sh` counted a pending auto-merge request as admission even when the merge queue was off, so it skipped the required-check wait and the admin merge, reported success, and the PR sat blocked. Now: with the queue off only a merged PR counts as admitted, so the release waits for the required checks at the exact head and merges as admin; with the queue on, a queue entry or an auto-merge request still counts.
