### Fixed — Factory merges

- **Approved merges queue for the target lock and land in order** — Was: a
  merge waiting on another merge of the same target polled the lock and was
  refused after 600 s with "TARGET LOCK BUSY … attempted nothing", even while
  the queue kept moving or the holder was still working, so each refusal
  needed a manual retry. Now: waiters take a place in a first-in, first-out
  queue that a paused waiter keeps, only the oldest live waiter takes the
  lock, and a waiter keeps its place behind any live merge. It is refused only
  when no live recorded merge holds the lock for 600 s, or after two hours. A
  daemon merge retry that meets an in-flight merge of the same delivery or a
  stuck queue stays armed instead of sending a refusal.
- **A merge no longer rebuilds generated output for minutes under the lock** —
  Was: an approved merge held the lock for 7–12 minutes (measured 418 s,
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
