### Fixed — Accounts

- **Antigravity usage no longer launches agy every minute** — Was: while an
  agy-supervised factory session was running, the hub ran `agy usage --json`
  about once a minute, all day. Each run started a full agy language server
  and left a log file (about 55 an hour, measured on one Mac). Each run also
  failed to start Cassy's MCP server, because the hub's service PATH has no
  `cas`. Now: a usage reading is reused for five minutes, the age Cassy
  already accepts for a Claude reading, and overlapping reads wait for the one
  probe in flight. When PATH has no `cas` this user can run, the probe adds the
  folder of the running `cas`, so agy can start the MCP server.
