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
  or the review's plan, policy or evidence. A conflict names the target to
  merge into the delivery. An approval whose queued merge was retired reports
  that retirement, not a held merge.
- **Unrelated landings keep queued merges (now tested)** — A main move that
  leaves the delivered patch unchanged already kept an approved or pending
  review. A test now replays two lanes through the queued merge: lane A
  lands, and lane B's approved or still-pending review lands B on the new
  main with no second review; a conflicting or patch-changing move still
  retires it.
