### Added — Hitchhiker's Guide

- **Authenticated Guide onboarding service** — Was: onboarding a project into
  Hitchhiker's Guide had no authenticated service enforcing caller project
  boundaries, vault checks, or credential-free Git remotes. Now: `Guide::onboard`
  scopes writes to the caller's own project, checks vaults with an isolated
  1Password token on apply, and refuses credential-bearing Git URLs.
