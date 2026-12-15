## Core Concepts

- **Supervisor context clear** - a supervisor hands off and restarts at an idle boundary once a turn reaches 90% of its budget: `factory.supervisor_context_budget_percent` (default 80, inherited from `~/.cas/config.toml`) of the model window that Claude, Codex, Grok or Antigravity reports or declares, never above an explicit `factory.supervisor_wake_input_budget`.
