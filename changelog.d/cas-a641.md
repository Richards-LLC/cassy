### Fixed — Codex account lifecycle hooks

- **Refresh lifecycle hooks before launch** — Existing integrated Codex accounts receive missing lifecycle hooks when a worker starts or a project is integrated. Cassy preserves custom handlers and registers trust against the resulting account configuration, restoring per-prompt context delivery through UserPromptSubmit.
- **Record native Codex hook support** — The harness parity table marks UserPromptSubmit and PostToolUse supported, backed by native firing evidence and their context-delivery regression.
