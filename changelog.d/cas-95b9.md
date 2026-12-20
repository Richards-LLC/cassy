### Fixed — Factory

- **Starting a factory leaves other projects running** — Was: `cas factory`
  (including `--new`) ended every session on the machine whose socket file was
  missing, so one project's launch could stop another project's supervisor and
  workers. Now: the launch only cleans up its own project's orphaned sessions;
  other projects keep running.
