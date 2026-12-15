### Changed — Build

- **MCP factory and server bindings** — Was: the MCP service, factory operations, server registry, supervisor build and factory test hooks were static traits with associated record types and constants, implemented directly on the MCP layer's application types. Now: each is an object-safe host trait over MCP-owned records, and `cas` installs the factory UI as that host when the library loads, so the MCP layer no longer names the factory UI's types.
