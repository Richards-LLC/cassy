### Changed — Factory

- **An OpenCode worker can be started on this machine's own Qwen4** — Was: every OpenCode spawn was
  refused, because the only proof on record was for version 1.18.23 on a hosted plan. Now:
  `cli=opencode model=local-qwen4/qwen4-35b` starts a worker on OpenCode 2.6.7. Other OpenCode models
  stay refused until each is proven, and the old hosted proof no longer counts.
- **A local OpenCode model must really be local** — Was: any provider named `local` counted as local.
  Now: Cassy reads the address from OpenCode's own settings and refuses one that is not on this
  machine. If the local server is down, the spawn says so and how to start it.
