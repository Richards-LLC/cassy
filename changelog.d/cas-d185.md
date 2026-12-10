### Fixed — Factory spawn

- **A worker spawned onto a conflicting delivery now knows how to carry it** — Was: when spawn could not replay a parked delivery onto its moved target because of a merge conflict, the worker was told "do not edit" and blocked, costing the supervisor a round trip to adopt it. Now: the worker is told to fetch, merge the delivery and the target into its branch without resetting it, push, and ask the supervisor for `rebind_branch`; the supervisor's notice says so. Other adoption refusals still block.
