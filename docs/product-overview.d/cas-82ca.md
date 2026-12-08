## Core Concepts

- **Antigravity harness** - `agy` runs as a supervisor or worker beside Claude, Codex, Grok and OpenCode; Cassy installs its guard hooks and MCP server into agy's user config before each launch and settles agy's onboarding and workspace-trust prompts so a pane starts unattended. Its PreToolUse guard runs inside a fail-closed `sh` wrapper (a missing `cas`, a crash or a hang refuses the call), `peer_transcript` can read an agy supervisor's conversation, and agy has its own column in the harness parity table and a typed conformance receipt that preflight reads.
