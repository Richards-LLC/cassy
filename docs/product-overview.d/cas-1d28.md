## Core Concepts

User-level `[factory.gateway] enabled` in `~/.cas/config.toml` applies across
all repositories unless overridden locally. When gateway mode is enabled, every
supervisor launch — from both Commander New Session and the CLI (`cas claude`,
`cas codex`, `cas factory`, `cas agy`, `cas grok`) — routes through the Home
Gateway for Claude, Codex, Antigravity (`AGY_LLM_GATEWAY_*`), and Grok
(`GROK_MODELS_BASE_URL` + `GROK_AUTH_PROVIDER_COMMAND`) without local OAuth
login prompts or `CAS_FACTORY_SUPERVISOR_ROUTE` overrides, failing closed when
the hub is unreachable. Commander New Session skips local folder probes, picks
a quota-balanced frontier default from live hub quota headroom, and removes the
direct bypass while gateway mode is enabled; disabling gateway mode preserves
direct launches.
