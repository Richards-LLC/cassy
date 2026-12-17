### Fixed — Reminders

- **A restarted supervisor can cancel reminders its earlier session set** — Was:
  a supervisor that came back under a new agent id got "not owned by this
  agent" from `remind_cancel` for its previous session's reminders, and the
  stale reminder still woke it. Now: the live supervisor that claimed the
  ended session's handoff in the same factory, directly or through earlier
  restarts, can cancel it, and a cancelled reminder never fires. Other
  agents and supervisors of other factories still cannot.
