### Fixed — Codex account lifecycle hooks

- **Refresh lifecycle hooks before launch** — Existing integrated Codex accounts receive missing lifecycle hooks when a worker starts or a project is integrated. Cassy preserves custom handlers and registers trust against the resulting account configuration, restoring per-prompt context delivery through UserPromptSubmit.
