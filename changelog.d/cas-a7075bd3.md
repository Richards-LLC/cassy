### Added — OpenCode

- **Start an OpenCode supervisor from Commander** — Was: New session did not
  offer OpenCode. Now: pick OpenCode, then one of its models. A model Cassy has
  not checked can't be picked, and when a local model's server is down the sheet
  says so and names the command that starts it.
- **Rewind and `!` commands for an OpenCode supervisor** — Was: Commander showed
  both as unavailable. Now: Rewind opens OpenCode's timeline, and a `!` line runs
  in its shell and shows the output.
- **How full an OpenCode agent's context is** — Was: Cassy could not say. Now:
  Commander's Usage shows the share left for a supervisor, and `worker_status`
  shows it for a worker.

### Fixed — OpenCode

- **A message waits while an OpenCode dialog is open** — Was: it could be typed
  into the dialog. Now: it is delivered once the dialog closes.
- **A message ending in an `@name` reaches an OpenCode agent** — Was: OpenCode
  opened its mention list and the message stayed unsent in the composer. Now: it
  is submitted like any other.
