## Core Concepts

- **Journey-registry CODEMAP nag suppression** — Repositories with a journey registry (`docs/qa/journeys.yaml` or configured `qa.registry.path`) skip `SessionStart` `<codemap-freshness>` banners and QA impact / task-snapshot stale-CODEMAP warnings, while `cas codemap status`, `cas qa journeys --status`, and fallback CODEMAP warnings on repos without a registry stay truthful.
