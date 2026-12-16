### Added — CI

- **`cas ledger ci` measures the CI baseline for a window** — Was: the cost
  and speed of landing a delivery were measured by hand from a capped
  `gh run list`, and the scorecard's park sensor counted only merges this
  machine recorded. Now: `cas ledger ci --since <time> --until <time>`
  (default: the last seven days) prints three numbers. They are the p50 and
  p90 minutes from first park to landing on main for Rust deliveries, the
  GitHub-hosted runner-minutes of lane and main push runs per landed delivery,
  and the count of red main CI runs. Landings come from main's first-parent
  merges, so another machine's merges count too. Rust uses CI's own
  `scripts/classify-ci-diff.sh`. Runs are read with paginated Actions queries,
  and jobs once per lane or main push run. `--json` gives every delivery and
  the minutes by workflow.
