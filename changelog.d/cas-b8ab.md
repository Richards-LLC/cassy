### Fixed — Commander

- **Reload Cassy for a disconnected supervisor** — Was: Reload Cassy refused
  with "the supervisor's live Cassy MCP PID and version are unavailable" when
  the supervisor's Cassy MCP had disconnected or left a stale duplicate, so the
  command meant to recover it could not run. Now: the reload is sent in both
  cases. Already current is reported only when exactly one live Cassy MCP runs
  the installed build, and the reload is confirmed only by a new Cassy MCP
  started after it was sent, never by one that came up while it waited for
  the supervisor's turn to end.
