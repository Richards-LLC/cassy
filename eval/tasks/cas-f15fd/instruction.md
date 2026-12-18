# Bug Report: `ci_completed` reminders fire multiple times per commit, arm on peer hosts, and misreport cancelled runs as success

## Observed Symptoms

An audit of factory reminder wakes over 24 hours across two hosts observed three distinct defects:

1. **Duplicate `ci_completed` wakes for the same commit/run:** 113 of 344 `ci_completed` reminder fires were for a commit SHA that had already fired for the same subscriber. For example, when both a manual cross-session `ci_completed` reminder (which resolves its workflow selector to a numeric workflow ID such as `"19"`) and an automatic delivery CI watch (which stores the workflow name such as `"CI"`) subscribe to the same commit, both reminders fire and wake the supervisor twice for the exact same GitHub run.
2. **Cross-host delivery watch arming:** 81 of 135 automatic delivery reminders fired on a peer host where the delivery's worker was not registered (e.g., a merge-crown peer host observing a synced remote `[CAS_PARK origin_machine=<other-host>]` delivery, including when the peer host had a retired local worker sharing the same display name). Conversely, a worker's own host still needs its local delivery watches even while another host holds the merge crown.
3. **Cancelled GitHub workflow runs reported as `"success"`:** A workflow run that GitHub concluded as `"cancelled"` (for example when a job was displaced) was rewritten and delivered as `"success"`.

## Expected Behavior

1. **Deduplicate `ci_completed` reminder wakes per `(SHA, workflow scope, subscriber)`:**
   - Two pending `ci_completed` subscriptions observing the exact same completed GitHub run(s) and attempt(s) for the same subscriber and SHA MUST deliver at most one wake — including when one subscription names the workflow (`"CI"`) and another uses its numeric workflow ID (`"19"`). The duplicate subscription is consumed cleanly without enqueuing a second prompt, while preserving completion observation state so automatic re-arming does not recreate duplicate watches.
   - Distinct subscribers (e.g., `sup` vs. `peer`), independent all-workflows (wildcard) vs. explicit-workflow subscriptions, and genuine reruns with a newer run ID or higher `run_attempt` on the same SHA MUST still fire normally.
2. **Arm automatic delivery reminders only on the owning host:**
   - Automatic delivery wake ownership and `arm_event` MUST refuse deliveries parked on a different origin machine (recorded via `[CAS_PARK origin_machine=...]`), even when the local host holds the merge crown or has a retired local agent with the same display name.
   - The host where the delivery's worker is registered MUST retain its local watches even when a remote host holds the merge crown, while merge authority (`owned_by`) stays with the crown holder when applicable.
3. **Preserve GitHub's `"cancelled"` run conclusion:**
   - Check-run inspection gates readiness (waiting while jobs in the run's check suite are still running), but MUST NOT rewrite a run whose GitHub conclusion is `"cancelled"` into `"success"`.

## Scope

Fix all three defects cleanly across the reminder store, delivery wake ownership, and CI watcher, and add focused regression coverage for each invariant and negative control.
