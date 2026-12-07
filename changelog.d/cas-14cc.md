### Added — Usage

- **Antigravity subscription usage** — Was: `cas limits` and Commander's Accounts showed only Claude and Codex usage. Now: both list Antigravity with one row per model group and window (used percent and reset time), read from the official `agy usage --json` through the usage cache with a 3-second limit. A missing `agy`, a signed-out or API-key login, or a timeout shows a plain unavailable row and leaves the other providers untouched.
