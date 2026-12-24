### Fixed — Scorecard

- **Park-to-merge counts every landed delivery** — Was: only merges made on
  this machine counted, so work landed by another machine or a pull request
  read as unmatched. Now: a parked delivery found on its fetched origin target
  counts as merged. The report says how many landings have no recorded time and
  leaves them out of the median and p90.
