## Primary Journeys

- **MCP `cas serve` hot-swap** - minor releases with backward-compatible additive tool schema changes hot-swap live MCP backends without requiring Reload Cassy, advertising `tools.listChanged: true` and emitting `notifications/tools/list_changed` while continuing to defer breaking schema changes.
