## Core Concepts

- **Antigravity subscription usage** appears beside Claude and Codex in `cas limits`, `cas accounts list` (human and `--json`) and the Commander Accounts sheet: one row per model group and window with used percent and reset time, read live from the official `agy usage --json` through the usage cache with a short time limit. A missing `agy`, a signed-out or API-key login, or a timeout shows a plain unavailable row.
