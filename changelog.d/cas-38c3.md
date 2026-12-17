### Fixed — Factory merges

- **Approved merges queue for the target lock and land in order** — Was: a
  merge waiting on another merge of the same target polled the lock and was
  refused after 600 s with "TARGET LOCK BUSY … attempted nothing", so each
  refusal needed a manual retry, and a paused or stopped waiter lost its
  place. Now: waiters take a place in a first-in, first-out queue, and only
  the oldest entry takes the lock. A parked, approved merge that queues also
  becomes a durable queue entry (its task, source SHA and merge options; an
  armed CI retry for the same SHA is converted, not duplicated). If the call
  stops waiting, or its process pauses or exits, the entry keeps its place
  and does not time out. When its turn comes and the lock is free, the daemon
  runs ordinary merge admission for it, without waiting on the lock. At its
  turn the daemon post-processes the result exactly as a supervisor's call
  would. A hold on a review is bound to that verdict, so the approval lands
  the merge with no retry. A hold only a person clears (a project hold, a
  peer ask, a failed review re-check, a production walk) gives up the place
  and sends one notice naming that hold. Red CI wakes the supervisor once,
  under the CI watcher's key. CI still pending at the turn gets two hours and
  then one notice. An entry whose factory session ended gives up its place.
  The queue is keyed by task, or by `merge-<sha>` for a merge that names no
  task, so a gate-held merge of an epic worktree also queues, not times out.
  A re-entry whose source moved is refused before it writes anything, and its
  intent keeps the authorized SHA. The call answers "TARGET LOCK QUEUED … No
  retry is needed", and an approved verdict's automatic merge reports that as
  held, not refused.
- **Merges stop rebuilding generated output for minutes under the lock** — Was: an approved merge held the lock for 7–12 minutes (measured 418 s,
  441 s and about 752 s), because the generated-output step re-ran the
  full-history reference-history generator for any merge whose target had
  picked up builtin edits. On one incident merge's inputs, its four
  regenerations under the lock took 459 s. Now: the generator runs only when
  the merge adds builtin content (the same four regenerations take about
  1–2 s each), and the lock is released as soon as the landing is published.
  A delivery that does change builtin sources still runs the generator under
  the lock.
- **The green-but-unmerged notice counts queued merges** — Was: it said "no
  merge was attempted" for deliveries whose merges were queued on, or holding,
  the target lock. Now: a merge of the current tip that is queued, holding
  the lock, or was queued since CI went green counts as an attempt, and the
  notice says no merge attempt is recorded.
