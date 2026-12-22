### Fixed — Factory

- **Reviews judge only the files a delivery changed** — Was: a worker who
  merged main into a backend-only branch could be asked for screenshots,
  because a stylesheet that arrived with main counted as the delivery's own.
  Now: the review uses the same file list as the park step, which leaves out
  files that only came in with a merge. A file whose merge conflict the worker
  resolved still counts, at park and in review.
