### Fixed — Cloud pull

- **`--full` stays full while another pull runs** — Was: a pull already running
  could save its position after `cas cloud pull --full` or a purge cleared it,
  so the next pull asked only for newer rows, without a word. Now: the cleared
  position stays cleared and the next pull asks for everything.
- **An occupied recovery id no longer stops the pull** — Was: a pulled memory
  whose recovery id was already taken failed every pull, and nothing after it
  arrived. Now: both copies are kept in `cas cloud conflicts` with a warning, and
  the pull continues. The warning ends when the id is free and the memory is saved.
- **A task or memory that fails partway no longer stops the pull** — Was: a
  failure while recording a pulled task's Cloud revision, or while giving a memory
  its recovery id, stopped the pull without naming the row. Now: the error names
  the row and the command that fetches it again, and the pull continues.
- **A busy database repeats the pull in both scopes** — Was: only a team pull
  tried again. A personal row, or a dependency in either scope, was reported and
  skipped, and stayed missing until `cas cloud pull --full`. Now: the pull is
  repeated up to three times before its position moves, and if the database is
  still busy the next pull asks for the same rows. The same goes for a lookup, a
  Cloud revision or a proof that met the busy database, and a knowledge pull stops
  there. `cas update` says on its progress line that the local database is busy.
- **A rule or skill is saved together with its Cloud revision** — Was: a rule or
  skill could be saved without it, and a repeated pull skipped the saved row. Now:
  both are saved or neither is, and the error names the row.
