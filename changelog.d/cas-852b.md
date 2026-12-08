### Fixed — GitHub budget

- **A spent GitHub quota waits for its reset and says when** — Was: once the
  shared hourly quota ran out, Cassy probed GitHub every two minutes, blocked
  repository lookups that use a different quota, and merges failed as
  "repository unresolved". Now: Cassy holds only the spent quota's calls until
  GitHub's reset and says "GitHub API quota exhausted until 4:08 PM ET";
  `cas doctor` shows how much quota is left and warns under a fifth.
- **CI audits leave quota for merges** — Was: `cas ci audit` called GitHub
  outside Cassy's budget, unlogged, and five audits in 35 minutes spent the
  whole hourly quota. Now: its calls are logged and honour the hold, a repeat of
  the same repository and window within an hour reuses the first read, and an
  audit that would leave under 1,000 calls for merges stops before reading jobs.
