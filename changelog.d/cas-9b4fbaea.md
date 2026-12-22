### Changed — Developer builds

- **Records about dead and retired workers have one home** — Was: the lock between a worker's close and its shutdown, retiring a dead worker and folding duplicate death notices lived in the MCP server, and the factory daemon reached them through 8 functions the application filled in. Now: they live in `cas-recovery`, a small library the daemon and MCP server call directly. Nothing about how workers stop or recover changes.
