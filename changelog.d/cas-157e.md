### Fixed — Reminders

- **A restarted supervisor can cancel reminders its earlier session set** — Was:
  a supervisor that came back under a new agent ID got "not owned by this
  agent" from `remind_cancel` for its previous session's reminders, and the
  stale reminder still woke it. Now: a reminder a supervisor sets in its
  factory records that factory and machine, and `remind_cancel` accepts the
  owner there or, once the owner has ended, the only live supervisor left
  in that factory on that machine. A cancelled reminder never fires. Other
  factories, other machines, workers and an owner ID reused elsewhere are
  refused, and reminders set before this change still need their exact
  owner.
