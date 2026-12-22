### Fixed — Cloud pull

- **An older delete no longer removes a newer dependency** — Was: a dependency
  recreated on this machine was removed, along with its queued push, when a
  teammate's earlier delete arrived. Now: the newer dependency and its push stay.
- **Sync fails when a pulled row was not saved** — Was: `cas cloud sync` exited 0,
  `cas update` said "up to date" and the startup sync recorded no error. Now:
  both commands exit nonzero and name the row, and the startup sync records the
  error. The hub's idle sync shows it too, and keeps its normal schedule.
- **Failed rows are named** — Was: spec, event, prompt, file change and commit
  link errors did not say which row failed, and a late team failure dropped the
  errors already collected. Now: each error names its row and how to ask for it
  again.
- **An unreadable revision no longer picks a winner** — Was: an older Cloud row
  could replace a newer local one when the local revision could not be read. Now:
  the row is reported and nothing is written.
- **Failed position and revision saves are reported** — Was: both were silent.
  Now: each appears as a pull error.
- **Proofs survive an alternate project spelling** — Was: a task's published proof
  was dropped when Cloud used the full repository name and the local task the
  short one. Now: both count as the same project.
