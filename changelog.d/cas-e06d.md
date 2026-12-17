### Fixed — MCP

- **Tool schemas now state the limits and kinds the server enforces** — Was:
  a worker sending `kind=blocker`, which the coordination schema listed, was
  refused; the `spawn_brief` 2,000-character cap, the 1,500-character task note
  cap and the `peer_transcript` required `message` regex were not in the
  schema; `report_cas_bug` refused a report without `description`. Now:
  `kind=blocker` from a worker is the `blocker=true` flag, the coordination
  schema lists each sender's kinds from the lists the server checks, the caps
  are published from the constants that enforce them, and `description` is
  optional (`title` and `actual` are marked required).
