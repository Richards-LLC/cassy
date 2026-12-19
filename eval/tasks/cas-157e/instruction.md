# Bug Report: Restarted supervisor cannot cancel reminders created by its previous session

## Observed Symptom

When a factory supervisor restarts or auto-clears and re-registers under a new agent ID (keeping the same supervisor display name in the same factory session on the same machine), trying to cancel a pending reminder set by its previous session via `remind_cancel` fails with:

> `Failed to cancel reminder: Reminder not found, not pending, or not owned by this agent: <id>`

Because the cancellation fails, the stale reminder remains pending and still fires minutes later, waking the restarted supervisor with an obsolete notice. This was observed repeatedly across supervisor restarts (e.g. a supervisor re-registering under 6 sequential agent IDs overnight and failing to cancel reminders #7127, #48, and #89 created by earlier sessions).

## Expected Behavior

1. **Rightful successor cancellation:** When a live supervisor session A sets a reminder inside its factory session and later shuts down, its rightful live successor session B (same supervisor name, same factory session, same machine, linked through recorded supervisor handoff continuity — including multi-hop chains A -> B -> C) can cancel A's reminder via `remind_cancel`. Once cancelled, the reminder is no longer returned as due and never fires.
2. **Direct owner, daemon, and legacy compatibility:**
   - The active creator session A can still cancel its own reminder directly.
   - Internal daemon/lifecycle cancellation by exact recorded owner ID continues to work unchanged.
   - Legacy/unscoped reminders (not bound to a supervisor factory scope at creation) remain cancellable only by their exact owner ID and are not inherited by a successor.
3. **Strict isolation boundaries:** Do **not** authorize cancellation by display name alone or by host-wide handoff claims alone. All of the following callers MUST still be refused:
   - An older incumbent supervisor in the same factory that did not succeed A.
   - A supervisor in another factory (even if it claimed A's host-wide handoff first) — and an unlinked supervisor in A's factory after another factory claimed the handoff.
   - A differently-named supervisor in the same factory that claimed A's handoff.
   - A supervisor on another machine, even with the same display name.
   - A worker in the same factory.
   - A new registration that reuses A's old agent ID in another factory or in a new registration epoch.

## Scope

Trace the real reminder creation and cancellation paths, fix the authorization boundary cleanly, and add focused regression coverage proving both rightful successor cancellation and the negative isolation cases.
