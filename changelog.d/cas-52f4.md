### Fixed — Footprint watchdog

- macOS footprint alerts include Cassy's subcommand, such as `cas hub serve`, using the existing subprocess-free argument reader. If arguments cannot be read, alerts keep the executable name.
