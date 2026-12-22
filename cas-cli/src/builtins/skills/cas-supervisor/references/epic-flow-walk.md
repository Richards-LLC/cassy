# Epic flow walk

1. List ParentChild children with `task action=dep_list id=<epic-id>` and
   fetch each with `task action=show`, closed ones included. Record every
   non-empty demo with its child ID; with none, skip the walk.
2. Inspect `<artifacts_root>/<project-key>/<epic-id>/LEDGER.md` (`[factory] artifacts_root`) and the epic notes first.
   If a pass is running or complete, resume its agent or consume its receipt
   rather than spawn a duplicate after a supervisor restart. Otherwise initialize the
   ledger with status `running`, epic tip, worktree, binary source,
   start/deadline and every child demo, then spawn exactly one verifier-class
   evidence agent against the assembled build and record its agent ID. This is
   evidence collection, not a close verdict: give it its own prompt with this
   procedure, not the sealed task-verifier close dispatch.
3. Split each channel/viewport into an independent sub-lane or use the pinned kit's
   `runSurfaceLanes` jobs; give each its own persona, browser profile and ledger.
   Give the agent `cas-qa-craft` and the ledger context, with one combined
   matrix time-boxed by `qa.pass_timeout_mins` in place of its per-task
   defaults. Row 1 is the combined demo happy path; map every child demo to
   explicit actions in that row or another cell. Across the matrix: at least
   three unmentioned conditions, at least one adjacent surface, zero replay
   cells after row 1, at most 8 cells. Name coverage that cannot fit as owed
   work in Honesty.
4. Keep the QA row grammar, labels, captures, constants grep and defect
   ownership. Dump visible terminal-state text from every affected surface: a
   surface fixed by one child must not contradict another child's. Map
   conflicting claims to child IDs and captures in Contradictions.
5. At the deadline, list each finding with severity and reach ([triage](workflow.md#phase-1-plan)).
   Finish the ledger with status `complete` and add exactly one epic note headed
   `Epic flow walk` with tip, child coverage, ledger path, counts and label
   split. Stop registered QA servers. A complete pass may still hold FAIL or
   NOT EXERCISED; completion is not approval.
6. Once the `batch_receipt` exists and the epic is integrated, call `task action=close id=<epic-id>`
   as the registered epic owner. With verification enabled, close returns the
   pending dispatch ID and bound head; ownership and assembly proof do not
   replace an epic verdict, and Cassy starts no automatic verifier for an epic.
   Use that dispatch for the sealed task-verifier review
   (`verification_type=epic`), or an authorized supervisor-direct verdict:

   `verification action=add task_id=<epic-id> dispatch_id=<dispatch-id> verification_type=epic status=rejected summary="<evidence verdict>" coverage='{"criterion 1":"findings"}'`

   `coverage` names every criterion and risk area `clean` or `findings`.

   Use `status=approved` only after accepting the evidence against the
   task-verifier's reject rules. If the tip changes beyond the one batch-fix
   re-walk, the receipt is stale: record `status=rejected` on the active
   dispatch, report the mismatch and owed work, and keep genuine deployment
   evidence; never rerun the whole walk. After approval, retry close; after
   rejection, keep the epic open until the owed evidence is resolved, and the
   next close opens a fresh dispatch.
