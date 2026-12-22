### Fixed — Factory

- **A worker's "tests passed" message restarts a held merge** — Was: when a merge was held because its tests had not run, the worker's message that they now pass was filed as a repeat, since the commit had not changed, and the supervisor was never woken. Now: the first such message after each hold wakes the supervisor. A second one with no new hold in between is still filed as a repeat.
