### Fixed — Cloud sync

- **The project crown is freed when an agy supervisor exits** — Was: agy runs no SessionEnd hook, and the factory teardown and the MCP server's exit deleted its supervisor without telling Cloud, so the crown stayed with the exited supervisor until its 15-minute lease ran out and the next supervisor was refused every lead-only action meanwhile. Now: both deletions queue the supervisor's Cloud shutdown whatever the end reason, Cloud releases its locks, and the next live supervisor takes the crown on its next heartbeat.
