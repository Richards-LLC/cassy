### Changed — Factory supervisor

- **Supervisors own the operator's goal** — Was: the startup envelope said
  "Coordinate only", so a 10-minute read-only job waited about an hour on a
  task, spawn and respawn, and a meeting mentioned in passing was not treated
  as a deadline. Now: the envelope leads with the operator's goal, then merge
  and verify, then housekeeping. Supervisors do short read-only work
  themselves while the operator waits, propose the next useful move, look up a
  named meeting and work back from its start, and get one independent
  whole-flow review before the first close of a money or data-integrity
  change. The ship-now rule is unchanged. The envelope stays about its
  earlier size, so a hook still shows it whole; a test pins that.
- **Open operator asks survive a supervisor restart** — Was: the successor
  saw the predecessor's operator directions only as message IDs, so an ask
  could be lost among dozens. Now: the handoff receipt and the successor's
  startup message list each ask from the ending supervisor's session with its
  Eastern time, whether it was answered and the next step. Every direction
  except a bare acknowledgement (ok, thanks, go) is an ask, so short asks
  count, and two asks that share a first line stay separate. Only an answer
  or status reply marks an ask answered; a receipt does not.
- **Meeting mentions start a calendar lookup** — Now: operator pane input or
  a verified Commander message that names a meeting, demo or call adds a
  directive to look up its start on the calendar.
- **Status claims need a fresh read** — Now: a supervisor reply that says
  merged, deployed, live, released or approved without a read of the source in
  the same turn gets an N-117 notice.
- **Repair directions start from the design** — Was: after a second
  verifier rejection, a supervisor could forward the findings as repair
  directions without checking the design behind them. Now: the G-172 hold
  notice and the startup envelope tell the supervisor to re-derive the design
  from the source before writing repair directions.
