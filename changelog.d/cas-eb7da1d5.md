### Fixed — Factory

- **A busy database no longer reads as a missing assignment** — Was: when
  SQLite was briefly busy as a worker registered, the supervisor was told the
  worker was idle without its task, even though it owned it. Now: Cassy checks
  again on the next pass and reports only an assignment that is really missing
  or still cannot be confirmed when the boot check ends.
