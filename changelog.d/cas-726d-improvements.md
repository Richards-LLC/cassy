### Fixed — Factory

- **An Antigravity supervisor launched without a model override gets the Neon default** — Was: `cas factory --supervisor-cli agy` (and Commander's New session → Antigravity) started the supervisor with `--model claude-opus-5-5`, the Claude supervisor lane's model, because the harness-switch repair skipped Antigravity. Now: a model inherited from another harness's lane is replaced by the selected harness's default for every harness, so the supervisor starts on `gemini-4-neon-xhigh`; a model you set explicitly is still kept.
