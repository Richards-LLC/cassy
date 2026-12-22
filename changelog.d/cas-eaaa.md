### Fixed — Factory merges

- **A failed remote check no longer looks like unpushed work** — Was: when Git
  could not read origin during an approved merge, Cassy could refuse with
  "contains work absent from its pushed tip" even though every tip matched.
  Now: the refusal reports the failed remote lookup, and the same merge goes
  through once origin answers.
