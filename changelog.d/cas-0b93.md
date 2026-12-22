### Fixed — Cloud pull

- **`--full` stays full while another pull runs** — Was: a pull already running
  could save its position after `cas cloud pull --full` or a purge cleared it,
  so the next pull asked only for newer rows, without a word. Now: the cleared
  position stays cleared and the next pull asks for everything.
