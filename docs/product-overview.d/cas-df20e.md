## Core Concepts

Unpinned frontier worker spawns (`standard` and `heavy` lanes, plus unpinned default
spawns) and daemon pre-merge verifier backend selection balance automatically across
Claude Opus 5.5, Codex GPT-6.3 Astra, and Antigravity (`agy_default` /
`gemini-4-neon-xhigh`) using live Home Gateway quota headroom with zero local
`~/.claude-*` or `~/.codex-*` folder dependency. Hub quota scoring respects
credential- and model-scoped hub cooldowns, skips providers at or above the
configured exhaustion threshold, and fuses real Antigravity headroom from local
`agy usage` when the hub omits Antigravity quota signals. Explicit `cli=` overrides
remain honored and fail closed when gateway mode is enabled and unreachable.
Supervisors see a compact one-line per-provider headroom summary in
`factory action=worker_status` and `<cas-state>`.
