## Core Concepts

- **Optional builtin skills (`[skills].optional`)** — Builtin skill sync retires the expired `cas-tdd` and `cas-nuxt-playwright` redirect stubs and omits `cas-frontend-engineering` and `cas-technical-drawing` from default project and user-level installs unless opted in via `[skills].optional` (project `.cas/config.toml` or user `~/.cas/config.toml`) or matched by root frontend stack detection (`cas-frontend-engineering`), keeping their bundled resources and scripts intact when enabled.
