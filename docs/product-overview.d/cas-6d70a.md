## Core Concepts

- **Skill invocation telemetry and `skill_impact` v2** - Cassy records append-only `skill_invocations` across MCP, `PostToolUse`, and transcript shell fallback with channel-agnostic deduplication, snapshots session skill catalogs at `SessionStart`, attributes Antigravity worker turns to their active `task_id`, computes authoritative `sessions.outcome` on session end and stop, and serves project-scoped, supersession-resolved, pre-aggregated `skill_impact` v2 reports with explicit attribution coverage and observational caveats.
