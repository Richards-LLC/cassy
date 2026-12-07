### Fixed — Delivery verification

- **Content gates share the delivery boundary** — G-56 now measures the same source range as review gates, so a worker syncing its target does not inherit imported files as delivery obligations. Explicit task-attributed ranges retain their recorded boundary.
- **Executable changes must survive** — A reverted executable bit no longer counts as present just because the script's blob is unchanged. Renamed scripts retain the same mode requirement at their resolved target path.
