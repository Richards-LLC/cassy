### Fixed — Factory

- **Startup and project discovery on macOS** — An old repository in a protected folder could stall MCP startup, factory GC reports and Commander’s project list. Cassy now skips protected paths during discovery and limits how long it waits for other repositories. GC reports flag incomplete inventories. Commander can show server errors, and a disconnected client no longer causes a panic when Cassy writes diagnostics.
