### Fixed — Factory merges

- **Approved merges queue for the target lock and land in order** — Was: a
  merge waiting on another merge of the same target polled the lock and was
  refused after 600 s with "TARGET LOCK BUSY … attempted nothing", even while
  the queue kept moving, so each refusal needed a manual retry. Now: waiters
  take a place in a first-in, first-out queue, only the oldest live waiter
  takes the lock, and a waiter is refused only when the queue makes no
  progress for 600 s. A daemon merge retry that meets an in-flight merge of
  the same delivery or a stuck queue stays armed instead of sending a refusal.
- **A merge holds the target lock for seconds, not minutes** — Was: an
  approved merge held the lock for 7–12 minutes, because the generated-output
  step re-ran the full-history reference-history generator (about 90 s) for
  any merge whose target had picked up builtin edits, and the same merge tree
  was rebuilt up to three times under the lock. Now: the generator runs only
  when the merge adds builtin content, the rebuilt tree is computed once per
  merge, and the lock is released as soon as the landing is published.
- **The green-but-unmerged notice counts queued merges** — Was: it said "no
  merge was attempted" for deliveries whose merges were queued on, or holding,
  the target lock. Now: a queued or in-flight merge counts as an attempt, and
  the notice says no merge attempt is recorded.
