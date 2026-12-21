### Fixed — Search

- **Code search reclaims abandoned index files** — Repeated code updates could
  leave gigabytes of segment files on disk. Each batch now opens a fresh writer
  and waits for merges to finish before releasing its lock. The next write can
  remove files untouched for an hour when neither index manifest references
  them. Active, pending and recently written files stay in place.
