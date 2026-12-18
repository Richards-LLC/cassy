## Core Concepts

Daemon-owned pre-merge verification supports Antigravity (`agy` / `gemini-4-neon-xhigh`)
alongside Claude and Codex (`[Agy, Claude, Codex]` for Agy deliveries and third
fallback for Claude/Codex), and routes all three verifier harnesses through the
Home Gateway when `factory.gateway.enabled = true` (or the session route is
`gateway`) without requiring local OAuth logins, failing closed if the gateway
is unreachable.
