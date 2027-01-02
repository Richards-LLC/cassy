### Added — Hitchhiker's Guide

- **Guide onboarding from CLI and MCP** — Was: onboarding a project into
  Hitchhiker's Guide was unavailable from the CLI or MCP and lacked a
  non-mutating preview path. Now: `cas guide onboard` and supervisor-gated MCP
  `guide action=onboard` preview missing details without writes, require explicit
  confirmation to save locally or sync, and report local vs verified synced
  status separately.
