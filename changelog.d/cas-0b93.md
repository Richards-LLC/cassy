### Fixed — Cloud pull

- **`--full` stays full while another pull runs** — Was: a pull already running
  could save its position after `cas cloud pull --full` or a purge cleared it,
  so the next pull asked only for newer rows, without a word. Now: the cleared
  position stays cleared and the next pull asks for everything.
- **An occupied recovery id no longer stops the pull** — Was: a pulled memory
  whose recovery id was already taken failed every pull, and nothing after it
  arrived. Now: both copies are kept in `cas cloud conflicts` with a warning, and
  the pull continues.
