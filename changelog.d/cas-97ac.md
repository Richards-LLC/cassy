### Changed — Build

- **Factory runtime host traits** — Was: the factory daemon, app and model catalog reached application services through static traits with associated types and constants, implemented for marker types in the MCP, CLI and factory adapter modules. Now: each is an object-safe trait installed once at library load, and the daemon owns the records that cross it, so the factory runtime no longer names application types.
