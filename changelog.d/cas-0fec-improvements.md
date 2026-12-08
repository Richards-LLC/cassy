### Fixed — Coordination

- **`peer_transcript` reads a Codex or Grok supervisor's own transcript** — Was: a worker asking for its own Codex or Grok supervisor, and a daemon answering a peer query for one, looked in Claude's transcript folders and answered "supervisor transcript is unavailable". Now: the lookup follows the harness the supervisor registered under, and a transcript is returned only when its session id names that supervisor's session, never on a shared working directory alone.
