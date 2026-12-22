### Fixed — Merge gate

- **One documentation check for CI, merges and missing-CI alerts** — Was: the merge gate and the missing-CI alert each guessed from the file path, so Markdown compiled into the binary could merge on a docs lint alone or lose its alert. Now: both run CI's own classifier, and any file the build embeds needs code CI.
