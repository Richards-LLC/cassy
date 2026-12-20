### Fixed — Factory

- **Merge review waits for park** — An early merge could promise automatic
  review and then stop when the worker parked. Cassy now asks the supervisor
  to retry after park when a new review is needed. The green CI alert names
  a stalled candidate preparation and its receipt.
