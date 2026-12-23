### Fixed — Factory builds

- **One worker's build folder no longer fills the disk** — Was: nothing limited
  a live worker's build folder; one reached 135 GB and Cassy refused every new
  build and worker on the machine. Now: when a worker's build ends with more
  than 50 GiB in `target/debug`, `cas factory worker-check` clears incremental
  state and test executables, and clears the whole folder if that is not enough.
  It never clears while Cargo is running in the folder; a process left behind
  by a finished test does not stop it.
- **Pinned spawns name the real capacity reason** — Was: with the disk full, a
  "Linux:" task on a Linux host was refused as having no eligible host. Now: it
  gets the same capacity answer as an unpinned task.
