### Fixed — OpenCode

- **OpenCode 2.x starts as a worker and as a supervisor** — Was: 2.x refused
  Cassy's launch flags, and with those removed a worker started without its
  Cassy role. Now: it starts under its own role, with its own session and
  database, and gets its first prompt once it is ready.
- **The model you name is the one that runs** — Was: OpenCode answered a wrong
  or missing model by quietly running another, once a free hosted one. Now: the
  launch stops and says which models are available. Session titles use the same
  model.
- **An urgent message no longer closes an OpenCode worker** — Was: Cassy
  cancelled with Ctrl+C, which quits 2.x. Now: the running turn stops, the
  worker stays, and the message arrives on its own.
- **A version that refuses Cassy's flags is reported** — Was: the worker's pane
  just exited. Now: `cas factory doctor` and the spawn name the refused flags.
