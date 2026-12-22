### Fixed — Cloud pull

- **`--full` stays full while another pull runs** — Was: a pull already running
  could save its position after `cas cloud pull --full` or a purge cleared it,
  so the next pull asked only for newer rows, without a word. Now: the cleared
  position stays cleared and the next pull asks for everything.
- **An occupied recovery id no longer stops the pull** — Was: a pulled memory
  whose recovery id was already taken failed every pull, and nothing after it
  arrived. Now: both copies are kept in `cas cloud conflicts` with a warning, and
  the pull continues. The warning stays until those copies are pruned.
- **A row that fails partway no longer stops the pull** — Was: a failure while
  parking a pulled task, recording its Cloud revision or marking its rejected push,
  or while giving a memory its recovery id, stopped the pull without naming the row.
  Now: the error names the row and the command that fetches it again, and the pull
  continues. A dependency repair that fails is reported and runs again.
- **A task that cannot be read is no longer taken for a missing one** — Was: when
  the local task could not be read, a pull could replace a different task that has
  the same id, or hide the local one. Now: the local task stays and the error names it.
- **A busy database repeats the pull in both scopes** — Was: only a team pull
  tried again. A personal row, or a dependency in either scope, was reported and
  skipped, and stayed missing until `cas cloud pull --full`. Now: the pull is
  repeated up to three times before its position moves, and if the database is
  still busy the next pull asks for the same rows. This holds for every
  read and write before the position is saved, except events: a repeat would store them
  twice, so an event that fails is named instead. A knowledge pull keeps its position
  too. `cas update` says on its progress line that
  the local database is busy.
- **A pulled row is saved together with what belongs to it** — Was: a rule or skill
  could be saved without its Cloud revision, a row from an unknown project without
  the mark that keeps it from being pushed, and a task without the note that says
  which proposal it came from. A repeated pull then skipped the saved row. Now: all of
  it is saved or none is. A restored proof also no longer changes the task's time.
