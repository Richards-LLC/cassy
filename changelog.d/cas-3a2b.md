### Fixed — Tasks

- **Task show and start reuse the predicted QA impact** — Was: every
  `task show` and `task start` recomputed the predicted journey impact; with the
  legacy Python selector this took 13–18 s and about 14 CPU seconds per read on a
  broad task. Now: the MCP server keeps the last 32 predictions. A prediction is
  reused while the task's scope and work target, the QA config, Git HEAD, the
  index, refs, the registry inputs and the working tree stay unchanged. Each
  named path's filter is compiled once, not once per tracked file.
  Authoritative delivered impact at park and close is still computed at the
  delivered commit.
- **Default task show drops old prediction tables** — Was: the default read
  replayed every saved predicted-impact snapshot table, and its QA line showed
  only the registry state and the journey count. Now: the saved snapshots stay
  out of the default notes. The QA line, at most 160 characters, gives the
  unowned, journey and live counts and the live journey ids. `full=true` still
  returns every snapshot and the structured impact.
