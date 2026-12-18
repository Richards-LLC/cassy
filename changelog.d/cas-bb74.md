### Changed — MCP Server

- **Allow additive MCP schema hot-swap** — `cas serve` now hot-swaps backends
  when `tools/list` changes are strictly backward-compatible (new tools, prose
  or title updates, new optional properties, superset enums, relaxed `required`,
  or compatible `$defs`/nested schemas), advertises `tools.listChanged: true`,
  and emits `notifications/tools/list_changed` when `tools/list` changes while
  continuing to fail closed on breaking or unrecognized schema changes.
