### Fixed — Footprint watchdog

- **macOS alerts name Cassy's subcommand** — Footprint alerts include arguments such as `cas hub serve`, using the existing subprocess-free reader. If arguments cannot be read, alerts keep the executable name. Both macOS and Linux classify processes by their native name so executable paths containing spaces remain counted.
