### Fixed — Coordination

- **`peer_transcript` returns only conversation from Claude Code sessions** — Was: a query could match Claude Code's other record types (`attachment` holding loaded CLAUDE.md and memory files, `system`, bookkeeping) and fill the 8 KB reply with text nobody said; the previous fix hid only `api-request*` records. Now: only `user` (prompts and tool results) and `assistant` records are searched, so any other record type stays out. Codex and Grok transcripts are unchanged.
