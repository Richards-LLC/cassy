### Fixed — Factory

- **Trunk merges go to a live crown holder** — Was: with two supervisors on
  one repository, the one without the crown was woken 24 times in a day to
  merge deliveries into the default branch and refused each time as
  lead-only (G-177). A crown holder that had stopped heartbeating kept
  refusing trunk merges until its 15-minute lease ran out, and Bestow could
  call a supervisor "not online" while its Commander card offered it. Spawns
  were routed to, and refused for, a peer last seen over three hours
  earlier. Now: the supervisor beside a live crown holder is told which
  deliveries are the holder's to merge and how to ask, never to merge them,
  next to any merge that is still its own. A delivery counts as a trunk
  merge exactly when `worktree_merge` would treat it as one: the same
  target (an epic child follows the epic's lane), in the same repository,
  against the same default branch. Every wake, readiness relay, director
  notice and crown watch asks that one question, and a queued merge prompt
  is withdrawn when the crown has moved to another supervisor. A live
  supervisor takes the crown from a holder with no live presence (no
  heartbeat within 300 s, read from a complete Cloud listing)
  when it merges into trunk or renews its claims (every two minutes), and
  the merge receipt, including an automatic merge after approval, says
  whose crown it took and why. Bestow uses the same online test as the
  Commander card, and leaving the crown where it is keeps the takeover
  receipt. Build and spawn routing skips a peer that is not live, and an
  unsent build-route ask to a peer that has left, or whose last observation
  is over 90 s old while the peer directory cannot be read, is retired so
  local admission decides.
