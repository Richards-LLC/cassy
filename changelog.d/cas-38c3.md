### Fixed — Factory merges

- **Approved merges queue for the target lock and land in order** — Was: a
  merge waiting on another merge of the same target polled the lock and was
  refused after 600 s with "TARGET LOCK BUSY … attempted nothing", so each
  refusal needed a manual retry, and a paused or stopped waiter lost its
  place. Now: waiters take a place in a first-in, first-out queue, and only
  the oldest entry takes the lock. A parked, approved merge that queues also
  saves a durable merge intent (task, source SHA and approval). If the call
  stops waiting, or its process pauses or exits, the intent keeps its queue
  place and does not time out. The daemon re-runs that merge through every
  merge gate when its turn comes and the lock is free. The call answers
  "TARGET LOCK QUEUED … No retry is needed", and an approved verdict's
  automatic merge reports that as held, not refused.
- **Merges stop rebuilding generated output for minutes under the lock** — Was: an approved merge held the lock for 7–12 minutes (measured 418 s,
  441 s and about 752 s), because the generated-output step re-ran the
  full-history reference-history generator for any merge whose target had
  picked up builtin edits (188.8 s on one incident merge's inputs; 0.09 s
  now), and the same merge tree was rebuilt up to four times under the lock.
  Now: the generator runs only when the merge adds builtin content, the
  rebuilt tree is computed once per merge, and the lock is released as soon
  as the landing is published. A delivery that does change hub-web or builtin
  sources still rebuilds that output under the lock: once to re-check its
  approval on the moved target, and once in the real merge.
- **The green-but-unmerged notice counts queued merges** — Was: it said "no
  merge was attempted" for deliveries whose merges were queued on, or holding,
  the target lock. Now: a merge of the current tip that is queued, holding
  the lock, or was queued since CI went green counts as an attempt, and the
  notice says no merge attempt is recorded.
