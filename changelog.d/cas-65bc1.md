### Fixed — Factory

- **An idle MCP backend no longer holds a CPU core at 100% during host retention** — Was: each automatic retention sweep checked every task and artifact key against the whole reference text one key at a time (tens of thousands of keys over about 100 MB), so one round ran for minutes past its 20-second budget, failed with "reference closure budget exhausted", and the next sweep started straight away. Now: all keys are matched in one pass, and later rounds scan only newly added references.
- **macOS releases keep a symbol copy** — `cas-symbols-darwin-arm64.tar.gz` holds the pre-strip binary, so `atos` can name frames from a `sample` of the shipped one.
