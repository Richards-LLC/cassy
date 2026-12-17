### Fixed — Reminders

- **A restarted supervisor can cancel reminders its earlier session set** — Was:
  a supervisor that came back under a new agent ID got "not owned by this
  agent" from `remind_cancel` for its previous session's reminders, and the
  stale reminder still woke it. Now: a reminder a supervisor sets in its
  factory records that registration, factory, machine and supervisor name.
  `remind_cancel` accepts that registration, or a live supervisor with the
  same name in the same factory and machine whose recorded handoff claims
  lead back to it. A cancelled reminder never fires. Another factory or
  name that claimed the handoff, an older supervisor that outlived the
  owner, other machines, workers and a reused owner ID are refused.
  Reminders set before this change still need their exact owner.
