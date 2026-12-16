### Fixed — Factory

- **Trunk merges go to a live crown holder** — Was: with two supervisors on
  one repository, the one without the crown was woken 24 times in a day to
  merge deliveries into the default branch and refused each time as
  lead-only (G-177). A crown holder that had stopped heartbeating kept
  refusing trunk merges until its 15-minute lease ran out, and Bestow could
  call a supervisor "not online" while its Commander card offered it. Spawns
  were routed to, and refused for, a peer last seen over three hours
  earlier. Now: the supervisor beside a live crown holder is told which
  deliveries are the holder's to merge and how to ask, never to merge them.
  A live supervisor takes the crown from a holder with no live presence (no
  heartbeat within 300 s) when it merges into trunk or renews its claims
  (every two minutes), and the merge receipt says whose crown it took and
  why. Bestow checks the same registry row the card does. Build and spawn
  routing skips a peer that is not live and leaves the spawn to local
  admission.
