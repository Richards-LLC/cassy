### Added — Hitchhiker's Guide

- **Supervisors can manage their own project's Guide entry and secrets** — Was:
  running `hitchhiker` against 1Password without prompts needed the service
  account token in the shell. Now: `cas guide token set` saves it in a private
  file, and `cas guide exec -- <hitchhiker arguments>` gives it to that one
  process. Workers cannot use it, and a supervisor gets only its own project's
  token.

### Fixed — Hitchhiker's Guide

- **Retired projects no longer block the Guide** — Was: one entry with
  `classification: legacy` made Cassy refuse all of `projects.yaml`. Now: the
  CLI, MCP and Commander read and save it.
