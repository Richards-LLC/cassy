# Task revision audit

Scope: client-side task upserts in personal and team sync, CLI and daemon.
The task's original incident is operator-reproduced on 4.82.0. At inspection,
the local row had already reached revision 15 and its queue entry was gone;
this audit does not claim the historical infinite refusal was still live.
The delivery adds a cursor-aware incident fixture before changing production
code. Runtime proof belongs to lane CI; no local builds or tests were run.

## Reproduction and confirmed gaps

At the start base, `team_push.rs:655-674` parks a task rejected with
`revision_conflict`, retaining its stale observed base. The existing GH #2318
settlement in `pull.rs:2306-2354` repairs a retained local park **if its row is
returned**. Its existing test always returns the row. Team pulls at
`pull.rs:4039-4067` always send the saved watermark: a previously consumed Cloud
revision is absent, so no settlement occurs. Both `sync_with_sessions` and CLI
`execute_sync_with_output` stop after their pull: even a repaired queue needs
another sync before Cloud receives the park.

The previous settlement also treats a lifecycle timestamp skip as safe to
rebase. For a rejected local park against an older competing Closed or
Cancelled row, that could authorize overwriting the remote lifecycle. The
new guard journals that competing decision before normal projection or LWW.

## Paths and rules

| Path | Revision rule | Reconcile behaviour | Verdict |
| --- | --- | --- | --- |
| `store/syncing_task.rs`, `sync_queue/task_intents.rs` | Local mutation receipts classify canonical committed state; these are distinct from Cloud revisions. | The durable outbox serializes the task and its authorized personal/team route. | Retained unchanged. |
| `sync_queue/queue_ops.rs` | Enqueue coalesces by entity, team and project; it never guesses a Cloud revision. | A new mutation or explicit retry makes a retained rejection eligible for another reconciliation attempt. | Retained unchanged. |
| `syncer/push.rs::with_base_revision` | Strip body revisions; attach only the observed numeric ledger revision. | Never clear a rejected known base or adopt a revision from a rejection. | Retained unchanged; shared by team and personal pushes. |
| `syncer/team_push.rs::push_team_upserts_for_type` | Canonical project routing precedes revision attachment; accepted receipts advance the ledger. | Complete row receipts and legacy itemized rejections both retain rejected tasks. Count-only LWW acknowledgements keep their existing contract. | Both response families covered by the recovery fixture. |
| `syncer/team_push.rs::settle_team_row_results` | `revision_conflict` is non-retryable until reconciliation. | Preserve the rejected payload and reason at the terminal retry threshold. | Retained unchanged. |
| `syncer/push.rs::settle_revision_receipts`, `settle_personal_row_results`, `push_batch` | Personal response families enforce the same stale-base rule. | Rejections remain parked, accepted revisions remain monotonic. | Personal parity covered by the same fixture. |
| `syncer/pull.rs::pull`, `pull_team_once` | Authenticate and scope incoming task rows before owner selection and revision settlement. | A rejected AwaitingMerge payload bypasses its saved cursor once; other task writes keep their incremental cursor. Missing rows become durable named conflicts. A normal pull keeps its cursor. | Fixed both scopes. |
| `syncer/pull.rs::upsert_task_with_owner_preference` | A newer body revision alone does not authorize a competing task lifecycle. | For a rejected local park, Closed, Cancelled, newer delivery cycles, explicit rework and mismatched parked deliveries remain journaled conflicts. An Open/InProgress row without a new lifecycle event may lose to the park. | Fixed before owner projection and timestamp/revision LWW. |
| `syncer/pull.rs::settle_task_revision` | Only an attributable, reconciled row authorizes a new base. | Preserve local park and append-only notes. Resolve equivalent registered origin aliases consistently with owner selection. Store vetoes and lifecycle conflicts stay parked. | Alias comparison aligned; prior safe GH #2318 settlement retained. |
| `sync_queue/revisions.rs::reconcile_pulled_revision` | An immediate SQLite transaction rejects older replay, rebuilds queued bodies from canonical state, then advances the ledger. | Only rejected parked-task payloads rebuilt by this pull earn the `reconciled` marker for a post-pull drain. | Existing transaction retained; task drain marker added. |
| `sync_queue/revisions.rs::park_revision_conflicts`, `pull.rs::report_task_revision_conflicts` | Unreconciled rows retain their old base and rejection reason. | Every successful pull names task IDs and inspection commands. A durable reconciliation marker prevents repeated full inventories; explicit retry/new rejection reopens the attempt. | Fixed silent cursor-consumed and missing-row cases. |
| `syncer/pull.rs::sync_with_sessions` | Push, pull, then one bounded drain of reconciled parked-task upserts only. | Reuse ordinary personal/team identity, provenance, payload, CAS and acknowledgement paths. A second rejection is reported, never looped blindly. | Fixed daemon path. |
| `cli/cloud.rs::execute_sync_with_output` | Same bounded drain after its existing single scoped pull. | Add successful retry task counts and refresh final backlog. Other queues are not drained again. | Fixed CLI path. |
| Personal/team task deletes and moves | Existing delete/move endpoint contract has no upsert revision reconciliation. | Existing provenance guards, move ordering and tombstone handling remain authoritative. | Unchanged; this delivery adds no delete retry or revision bypass. |

## Proof and limitations

The two tests in `cas-cli/tests/sync_revision_recovery_test.rs` are registered
in the existing `cloud` integration target. They use production task writers,
real disposable SQLite stores, revision-CAS HTTP responses and a cursor-aware
pull producer. Six recovery variants cover team/personal daemon sync, team CLI
sync and row/legacy receipts; six negative variants cover competing terminal
states and absent rows in both scopes across two syncs. Recovery checks a
separate merge owner's pull. Existing sync tests are unchanged.

The historical refusal is recorded in the task description. The new regression
was written before the fix but was not executed on the old code: local tests
and builds were explicitly prohibited. A source trace predicts its old-code
failure at the Cloud status assertion; execution and the exact result must be
read from CI. These fixtures do not run the live two-machine merge or prove a
Cloud deployment. No Cloud protocol, schema migration, or public API changes.

The CLI retains an initial rejection in its round's errors even when its final
retry succeeds; the retry count and final backlog also report the actual
outcome. That initial error is a fact from the first push, not evidence that
the final Cloud row is still unparked.

## First CI repair

Run [47912078945](https://github.com/Richards-LLC/cassy/actions/runs/47912078945)
on ca1b3381420a501f35437b1520ab1ba92d1fa629 compiled the delivery and failed
three tests. The existing cas_d655 test requires its rejected InProgress note
edit to retain `since=prior_cursor`; the replay and drain now select parks
only. Existing tests remain unchanged. The new negative test counted a normal
`types=task_dependencies` snapshot as another task envelope; its cursor checks
now select entity envelopes only. Personal dependency healing now uses the
actual request's cursor presence after recovery clears it. The new CLI fixture
omitted required TeamProject counts; it now serializes the production response
type, using the same fields as team_registration_test's private fixture helper.
The recovery test reached the CLI variant after its daemon variants succeeded;
its full matrix still requires a green run on the repaired tip.
