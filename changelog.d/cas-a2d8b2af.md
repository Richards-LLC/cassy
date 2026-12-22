### Changed — Developer builds

- **Messages, wakes and holds have one home** — Was: the rules for which supervisor hears about a task, why a task is held and who a message is from were split between the MCP server and the factory daemon, which reached each other's half through 34 functions the application filled in. Now: they live in `cas-notices`, a small library the daemon, MCP server, hub and hooks call directly. No message, wake or hold changes.
