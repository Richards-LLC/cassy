---
task: cas-5bb2
type: bug
---

- Preserve unmerged pending deliveries (both anchored and start-only open-PR deliveries, from `InProgress` or `Blocked`) across graceful worker shutdown and unexpected worker death by parking them in `AwaitingMerge` with their single verified branch and tip recorded via `record_park`, keeping existing anchors, worktrees, and ordinary verification gates intact so supervisors can merge/reconcile or run `task action=request_changes` before reassignment without hitting an `Open` deadlock.
- Derive released-to-Open vs preserved-pending-delivery lists from actual final task state across shutdown receipts, `<worker-died>` relays, folded death summaries, undelivered relay triage, and auth-failure notices so preserved deliveries are never misreported as released to `Open` or ready to reassign.
