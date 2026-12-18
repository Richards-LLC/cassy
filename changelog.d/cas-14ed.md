### Changed — Hooks & QA

- **Suppress CODEMAP staleness nags when a journey registry exists** — Repositories with a parseable journey registry (`docs/qa/journeys.yaml` or configured `qa.registry.path`) no longer emit `WARNING: CODEMAP is stale (...)` banners in task gate snapshots / QA impact tables or `<codemap-freshness>` warnings in `SessionStart` context. Explicit `cas codemap status`, `cas qa journeys --status` (`UpkeepReport`), `.claude/CODEMAP.md` unowned-file area labeling, and fallback staleness warnings for repositories without a journey registry remain unchanged.
