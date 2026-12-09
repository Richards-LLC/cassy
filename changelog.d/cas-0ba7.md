### Fixed — Factory

- **A parked delivery reaches Cloud when it is parked, not up to a minute later** — Was: a park woke its merge owner at once but its row reached Cloud only on the daemon's 60 s sync tick, so a peer supervisor that merged straight away was refused with "Cloud reports in_progress". Now: the park pushes its own task row to Cloud under the sync lease before anyone is woken, for in-budget and late-finishing closes alike; a busy lease or an unreachable Cloud leaves the next tick as the fallback.
