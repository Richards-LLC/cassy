### Fixed — Factory

- **Retry a failed landing after the target advances** — Previously, a failed
  candidate could block a delivery even after a fix landed on the target branch.
  Cassy now rebuilds the candidate on the new target commit without asking the
  worker to park the delivery again.
