### Fixed — Telemetry & Skill Impact

- **Append-only `skill_invocations` telemetry and `skill_impact` v2** — Was:
  `skill_impact` reported `usage_count=0` across builtin skills, lacked
  installed-vs-surfaced-vs-invoked separation, missed Antigravity worker
  `task_id` attribution, and left ended `sessions.outcome` rows `NULL` or
  `abandoned`. Now: migration `m317` adds append-only `skill_invocations` (with
  channel-agnostic `event_key` deduplication and update/delete abort triggers)
  plus `session_skill_catalogs`/`skill_catalog_members`, captures invocations
  across MCP (`cas_skill_show`/`cas_skill_use`), `PostToolUse` (Claude, Codex,
  Antigravity verified skill reads), and `quality_turns` transcript shell
  fallback + Antigravity worker `task_id` attribution, upgrades `skill_impact`
  to pre-aggregated project-scoped supersession-resolved v2 with mandatory
  `coverage` and `observational_caveat`, and computes `sessions.outcome` from
  authoritative SQLite state on both `SessionEnd` and `Stop`.
