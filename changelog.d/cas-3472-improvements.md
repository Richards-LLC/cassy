### Fixed — Epics

- **A closing supervisor can no longer take an epic from a live owner whose status went stale** — Was: when a supervisor's old session had ended and a new session registered under the same name, a stale status on the new session let the old session's end receipt count as proof the owner was gone, so another supervisor adopted and closed the epic. Now: any registered supervisor under that name decides on its harness process alone, and the old receipt only counts when nothing is registered under the name.
