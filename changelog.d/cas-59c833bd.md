### Fixed — Factory

- **Keep automatic reviews on the selected harness** — Was: a Codex reviewer could fall back to Claude when quota ran out. Now: set `factory.strict_cli = true` and `llm.reviewer.harness = "codex"` in the project configuration to keep reviews on Codex and leave unavailable reviews ready for retry.
