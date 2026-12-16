### Fixed — Commander

- **Reload Cassy for a disconnected supervisor** — Was: Reload Cassy refused
  with "the supervisor's live Cassy MCP PID and version are unavailable" when
  the supervisor's Cassy MCP had disconnected or left a stale duplicate, so the
  command meant to recover it could not run. Now: the reload is sent in both
  cases. Already current is reported only when exactly one live Cassy MCP runs
  the installed build, and the reload is confirmed only by a Cassy MCP whose
  process started after the reload was actually sent: for Claude, after the
  Enter that submits the reconnect reached the supervisor; for Grok and agy,
  after the panel's reload key reached it; for a restart, after the old
  supervisor was torn down. A Cassy MCP that was already running by then never
  confirms it, even one registered later, and a reload whose Enter or key is
  still pending or failed, or whose restart has not torn the old supervisor
  down, confirms nothing. A Cassy MCP that has exited but is not yet reaped
  counts as neither current nor a confirmation, and on macOS a later
  wall-clock change no longer moves the time the reload counts as sent.
