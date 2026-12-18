### Fixed — Factory

- **One wake per parked delivery** — Was: a parked delivery could emit duplicate
  supervisor wakes from an automatic `ci_completed` delivery reminder (even when
  CI had already settled at park or a merge receipt was already in flight), a
  racing `branch_contained_in` wake, and director `READY TO MERGE` relays (both
  while a merge receipt was in flight and across supervisor respawns). Now: the
  `task_awaiting_merge` park wake includes observed CI state and skips arming a
  redundant `ci_completed` reminder when CI is already settled, `ci_completed`
  and `branch_contained_in` delivery reminders become state-only updates while a
  merge is in flight, director `READY TO MERGE` never emits while a merge
  receipt or retry is in flight, and `merge_ready` dedupe keys by delivery
  episode rather than supervisor agent ID.
