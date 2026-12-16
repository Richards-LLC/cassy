### Changed — Build

- **Factory runtime host traits** — Was: the factory daemon, app and model catalog reached application services through static traits with associated types and constants, implemented for marker types in the MCP, CLI and factory adapter modules, and the director imported CLI and MCP code directly. Now: each, including the director, uses an object-safe trait installed once at library load, and the factory runtime owns the records that cross it, including worker liveness, so the factory runtime no longer names application types.
