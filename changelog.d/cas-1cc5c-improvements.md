### Fixed — Hooks

- **Remote ssh runs are bounded per statement** — Was: one `timeout` anywhere in a remote command (`timeout 1 true; python3 x.py`) let a long interpreter run orphaned, and `bash -lc '...'` payloads were not read. Now: each interpreter statement needs its own `timeout`, and a shell payload inherits the `timeout` that wraps it.
