### Fixed — Commander

- **The Codex model label follows a switch made in the terminal** — Was: after
  `/model` in a Codex supervisor's own terminal, Commander kept showing the
  earlier model until that supervisor's next session start, minutes later.
  Now: Cassy reads the setting Codex applied from the supervisor's own session
  record on its usual one-second read, so the header follows on the next
  refresh. A retired supervisor's record and another thread's settings never
  change the label, and a pick that was only requested still does not.
- **A refused supervisor command keeps its reason** — Was: when a supervisor
  refused a Commander command such as a model pick, the hub audit kept only the
  request, so the reason could not be read afterwards. Now: the hub audit keeps
  a `supervisor_command_receipt` row with outcome `failed` and the reason
  Commander showed.
