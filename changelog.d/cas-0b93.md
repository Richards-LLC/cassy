### Fixed — Cloud pull

- **`--full` stays full while another pull runs** — Was: a pull already running
  could save its position after `cas cloud pull --full` or a purge cleared it,
  so the next pull asked only for newer rows, without a word. Now: the cleared
  position stays cleared and the next pull asks for everything.
- **An occupied recovery id no longer stops the pull** — Was: a pulled memory
  whose recovery id was already taken failed every pull, and nothing after it
  arrived. Now: both copies are kept in `cas cloud conflicts` with a warning, and
  the pull continues.
- **A task or memory that fails partway no longer stops the pull** — Was: a
  failure while recording a pulled task's Cloud revision, or while giving a memory
  its recovery id, stopped the pull without naming the row. Now: the error names
  the row and the command that fetches it again, and the pull continues.
