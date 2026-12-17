### Fixed — Verification

- **A repair round no longer rejects on a new edge case in code it did not change** — Was:
  every pre-merge review could reject for any reproduced correctness finding,
  so each repair round raised a fresh, smaller edge case (a dependency outage,
  two servers racing at the same instant) and one delivery bounced up to ten
  times. Non-blocking findings were dropped between rounds, so a later review
  could raise them again. Now: findings carry `triage.likelihood`
  (`common_path`, `needs_concurrency` or `needs_outage`), and only a common-path
  correctness or safety finding blocks. On a repair review a finding blocks only
  when a repair commit wrote its line in the reviewed candidate (target-branch
  changes merged in do not count), it restates an unresolved prior blocker
  (same file, category and problem, at that blocker's line carried into the
  candidate), or it carries `triage.regression` evidence; every other finding,
  including one without a line or another occurrence of the same problem, is
  recorded as a known limit, and the summary says how many. The next
  review receives `review.known_limits` and is told not to raise them again.
  The first review is still one whole-flow pass, and NOT VERIFIED criteria still
  reject.
