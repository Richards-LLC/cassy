### Fixed — Cloud sync

- **A team-linked sync reports the task status change it applied** — Was: when a team pull cancelled, closed or held a task, the final `cas cloud sync` receipt, human and JSON, omitted the status change although the task had changed. Now: the combined receipt carries the team's task status transition, joined to any personal one.
