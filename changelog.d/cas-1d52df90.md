### Fixed — Cloud sync

- **Legacy team queue cleanup and `cas cloud queue --rebuild`** — Was: legacy
  team task rows without a `project_id` could stall or duplicate queued uploads
  with no safe rebuild command. Now: legacy team rows fold into routed edits
  automatically, and `cas cloud queue --rebuild [--ids] [--dry-run]` previews or
  rebuilds upload payloads from current local state.
