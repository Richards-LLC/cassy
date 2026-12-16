### Fixed — Commander

- **Reload Cassy for a disconnected supervisor** — Was: Reload Cassy refused
  with "the supervisor's live Cassy MCP PID and version are unavailable" when
  the supervisor's Cassy MCP had disconnected or left a stale duplicate, so the
  command meant to recover it could not run. Now: the reload is sent in both
  cases. Already current is reported only when exactly one live Cassy MCP runs
  the installed build, and the reload is confirmed only by a Cassy MCP whose
  process started after the reload was actually sent; for Claude, after the
  Enter that submits the reconnect reached the supervisor. A Cassy MCP that was
  already running by then never confirms it, even one registered later, and a
  reconnect whose Enter is still pending or failed confirms nothing.
