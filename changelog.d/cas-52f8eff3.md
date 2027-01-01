### Changed — Factory

- **Pre-merge verification is advisory by default** — Was: automated pre-merge
  verification blocked merges and enforced G-172 repeat-rejection locks by
  default. Now: `verification.advisory_only` defaults to `true`, reporting
  findings as non-blocking supervisor notices while merges proceed, with
  `cas config set verification.advisory_only false` available for strict
  blocking.
