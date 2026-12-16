### Fixed — Factory

- **A retired pre-merge review says why** — Was: every retired review woke
  the supervisor with "The delivery or target moved, so review … was retired
  and its queued merge was dropped; nothing landed", including a rejection
  whose automatic repair had already returned the delivery to its worker. On
  Dec 16 the 12 such wakes on one machine were rejections and revised
  deliveries; none was a main move. Now: a rejection reads as the rejection
  and says the worker's next park gets a new review, with no merge to retry.
  A retirement names what changed: the delivery branch, a main move that
  conflicts with the delivery, a main move that changes the delivered patch,
  or the review's plan, policy or evidence. A main that took part of an
  approved patch counts as changing it. A conflict names the target to
  merge into the delivery. An approval whose queued merge was retired reports
  that retirement, not a held merge.
- **A main move during the merge lock wait retires the review** — Was: an
  approved merge that waited for the target lock while another lane landed a
  change to its delivered patch was refused with "the approval stands, retry"
  and kept its stale approval. Now: the merge retries once from the moved
  main, so the review is retired and a new one requested, or a conflicting
  delivery returns to its worker.
- **Unrelated landings keep queued merges (now tested)** — A main move that
  leaves the delivered patch unchanged already kept an approved or pending
  review. A test now replays two lanes: lane B's merge is queued on its
  approved or still-pending review when lane A lands, including while B waits
  for the target lock, and B lands on the new main with no second review; a
  conflicting or patch-changing move still retires it.
- **A re-check that cannot run keeps the review** — Was: when Cassy could
  not re-check an approval on a moved main (the merged tree's generator
  failed, or git could not read the patch), it counted that as a changed
  patch, retired the approval and requested no new review. Now: the merge is
  held with "review … still stands, but Cassy could not re-check it", the
  approval is kept, and the supervisor retries once the cause is fixed.
- **A conflict found by the merge's fetch returns the delivery** — Was: when
  the cached main was stale, the conflict check passed, the merge's fetch
  then showed a conflict, and the merge failed with a build error while the
  task stayed awaiting merge and its worker was never told. Now: the
  conflict check runs again on the fetched main, and the delivery returns to
  its worker with the conflicting paths.
