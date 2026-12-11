# One staging walk per batch

Batch QA is the built-in default for fresh projects and new machines.
Opt into per-delivery evidence with
`cas config set qa.mode per_task`. QA keys resolve per key from project
`.cas/config.toml`, then user `~/.cas/config.toml`, then built-in defaults.
An unreadable or invalid user QA config warns and is ignored; invalid project
config still reports its error. The setting is operator-owned. No background
process is added.

In batch mode, an implementer's pre-merge close still checks added test skip
and focus markers. For a rendered delivery, park requires a strict sweep in the
task evidence directory (`visual-qa/visual-qa.json`) and a PASS or FAIL row in
`LEDGER.md` citing a changed-state PNG from that run. A strict sweep with findings
can be compared with a separate strict base sweep (`visual-qa-baseline/visual-qa.json`)
over the same pages. API-only and demo-only deliveries do not need this evidence.
A logged supervisor waiver can waive the park requirement. That paragraph describes
`qa.visual_gate = "delivery"`. Under the default `qa.visual_gate = "release"`,
park, review and merge do not require visual evidence, a walk or a waiver. The
release batch walk is the only visual check, and it holds the release when it
fails. A rendered delivery whose tip carries a passed or waived QA round, landed
or not, owes no release walk. A delivery whose own sweep fails, with no base sweep showing that the
findings came before it, is still held at park. Cassy defers the
journey walk, not the visual sweep, and does
not automatically dispatch a per-task QA pass. Resolved batch mode owns park
proof even when target refs are unavailable; unavailable ancestry does not
require an implementer's per-task bundle. Proven integrated deliveries retain
their final-close evidence path rather than acquiring new deferral. Repeated parks
with unknown ancestry remain deferred. Known integrated deliveries with recorded
debt still require the batch receipt before they close, and the final transition
guard enforces that debt independently of QA mode. A park opens no per-task round
and merge and close wait on none; deferred batch evidence is still owed.

Once per release, at the frozen tip after the fix-diff re-review, the supervisor
builds a candidate, walks the combined batch matrix and records the reviewed
revision.
In qa.mode=batch, recording QA retries close using each delivery's existing merge approval. A QA receipt cannot replace that approval. A deferred delivery reports its remaining QA or verification gate. Covered QA anchors are not offered again. The supervisor gets one
offer per distinct uncovered delivery set. Advancing main alone stays quiet; a
changed set receives an offer naming the current published tip in its receipt call.

For parked deliveries already on `origin/<target>`, Cassy offers the supervisor
the exact receipt call once per target branch and live parked task set. Unrelated
merges that only move the target tip do not repeat it. A new task set receives
an offer using the current target SHA; the supervisor still records the receipt.

Offers belong to the epic's current verification owner. Ownership transfers
create a new offer for that owner; an owner absent from this machine never
falls back to an unrelated supervisor. Delivery and inbox reads recheck both
ownership and outstanding QA. Old hourly `qa_batch_overdue` notices and offers
already covered by QA are withheld with their stored history retained, even
when a different close gate still holds the shipped task open.

While building, implementers capture before/after evidence at 390 and 1440
pixels for visual changes. A non-implementer walks the frozen-tip candidate (or
deployed staging where one exists), capped per release, and writes one ledger
citing that evidence; uncovered changes are `NOT EXERCISED`. Include only tasks that passed;
failed or unreviewed tasks remain open.

Before the walk, run `cas qa ledger init --task <batch-task-or-epic>
--covers cas-delivery-a,cas-delivery-b` with every intended receipt delivery.
The generated `covers:` header names those IDs; without `--covers`, init uses
its owner task. Before publishing, run `cas qa ledger check <path>
--task <batch-task-or-epic> --covers cas-delivery-a,cas-delivery-b` with the same
set. Missing, malformed or incomplete coverage fails preflight. QA and release
receipts enforce declared coverage even when other tasks appear in the prose.
Historical ledgers without this header retain their existing receipt checks.

Publish the ledger using `artifact action=publish task_id=<batch-task-or-epic>
path=<absolute-ledger-path>`. Cloud storage is optional: a locally published
artifact is sufficient. A live registered supervisor who did not implement
any listed task records the receipt through the verification MCP tool. Prior
lease owners, completion-receipt workers, QA-round implementers, preserved
factory branch owners and exact Git actors on delivery anchor history also
count as implementers after reassignment. Integration and verification alone
do not count as implementation.

QA and closes can run on different machines. Recording a receipt adds a
reserved `QA_BATCH_RECEIPT_PROOF:` line to each listed task, and task sync
copies it into the other machine's receipt store, so either machine's close
gate and `verification show id=<qab-id>` accept it. The ledger file stays on
the machine that recorded it: the peer accepts the SHA-256 and size checked
there, and still byte-checks a ledger that is published locally. The
independent-author check runs against the closing machine's own record of who
implemented each task.

Code review happens before each delivery merges, including Tier 1 in batch
mode. The release cut computes its verdict from those existing approvals
(local or peer) and the green frozen-train full-set receipt. A missing
approval is reported by task ID before push or enqueue. No release review
ledger or recorder identity participates in code acceptance; a QA receipt
cannot replace a missing merge approval. The merge queue still proves the
final release tree before `main`.

Historical release ledgers remain readable. New release-review ledgers are
refused before recorder identity is resolved; deliveries use their existing
approvals.

Use the verification MCP tool:

```json
{
  "action": "batch_receipt",
  "task_ids": ["cas-a123", "cas-b456", "cas-c789"],
  "staging_sha": "<full 40-hex reviewed commit>",
  "ledger_artifact_id": "art-1234abcd",
  "ledger_path": "/absolute/path/STAGING-LEDGER.md",
  "ledger_author": "qa-reviewer-name"
}
```

The staging commit must be on the task's configured target branch. Configure
staging as the delivery target when staging is the integration destination. A
SHA on an unrelated branch does not establish containment. Containment uses the
merge gate's local-or-origin rule, so a stale origin does not hide local
integration. Refresh target refs before recording.

A release walk of a production candidate may run as its own no-code task. Name
only that task in `task_ids`, with `staging_sha` set to the PR head its
published PASS ledger walked (`build:` equal to that head, `covers:` naming the
walk task). The receipt then covers every deferred rendered delivery that head
carries into the production branch, each still checked as above, and the
ledger must pass each affected journey with a capture from that build. A
`PRODUCTION_BATCH_QA_REQUIRED` refusal names this command for its candidate
and states the walk it requires in these fields:

| Field | The walk publishes |
| --- | --- |
| `walk_build` | the ledger's single `build:` header |
| `walk_asset_hash` | the git hash of the committed bundle directory at the candidate; `none` when it commits no bundle, which leaves the walk bound by the candidate tree and rendered-path drift |
| `walk_asset_root` | the bundle directory that hash reads: `qa.asset_root`, else `hub-web/dist` where the candidate commits it; absent when neither names a bundle. A bundle change under it after the walk re-opens the walk as `drifted_paths=<root>` |
| `walk_bundle` | the base sweep report, at this path beside the ledger |
| `walk_sweep` | the flags that sweep ran with, against `walk_build` |
| `walk_matrix` | the viewports and color schemes every sweep covers: `320x568,390x844,1440x900/light,dark`; a missing frame holds the receipt |
| `walk_journeys` | the live `main_journeys` of the candidate's registry that a rendered delivery affects and that open at a rendered entry; none when it reads `none` |
| `walk_fallbacks` | the rendered deliveries that select none of those journeys, each owing its own changed-state row; none when it reads `none` |
| `walk_journey_evidence` | the id of the rule each journey's PASS row follows: `native_or_sweep`, below |

The refusal also names the `verification action=qa_waive` call for the
delivery. A logged waiver on the parked tip admits the merge in place of the
walk, and keeps admitting it after the target moves, while the candidate is
that same tip, the delivery's diff over its merge base is unchanged and the
target only moved forward. A new delivery commit needs a walk or a new waiver;
the release walk still covers the shipped build.

The base sweep covers the matrix at rest and at least one PASS row cites one
of its captures. Each `walk_fallbacks` delivery, a rendered delivery with no
selected main journey, owes its own changed-state cell: a PASS row whose id is
its task id, citing a capture of the base sweep. The cited file binds the row:
the sweep must list it with the same bytes; the row's cell is free text. When
the row is missing, `walk_fallback_rows=line<N>:<condition>` names why each of
that delivery's rows failed (`not_pass`, `evidence_missing`,
`capture_not_in_sweep`, `capture_bytes_differ`), or `none` when it has no row.
A PASS row of another id or
a row not exercised does not stand in for it, and each delivery cites a frame
of its own because one frame cannot grade two rows. Each `walk_journeys` entry is a PASS row
whose id is the journey, citing a capture of that journey from one of two
sources; the refusal carries them as `walk_journey_evidence=native_or_sweep`:

- **Native.** The project's journey runner (journey-eval) run on the candidate
  into the ledger directory. Its `journey-receipt.json` and `journeys/` captures
  record passing native tests, the candidate build and the entry assets the base
  sweep observed; the capture's cell is the journey's page plus `[step-N]`. The
  runner serves from its own origin, so the build binds it, not the origin. It
  is the only source for a journey that needs live hub state, which a
  mocked-HTTP sweep cannot reach.
- **Sweep.** The journey's own `runVisualQa` call on the same served origin and
  build, into `walk/<journey>/visual-qa` beside the ledger. The call names one
  state per registry step, `step-1` to `step-<steps>`, and the sweep holds each
  state at every `walk_matrix` frame.

A base-sweep frame, a capture from another build, or a row whose id is another
journey is not journey evidence. A sweep served from another origin, or whose
build differs from the base sweep's, is refused as
`PRODUCTION_BATCH_QA_BUILD_MISMATCH`. The refusal, `cas qa ledger check` and the
verifier's walk review all apply this one rule (`journey_evidence_rule` in
`qa_batch/production.rs`).

A walk worker cannot record its own batch receipt: the supervisor records it
after the worker parks. The verifier reads the receipts recorded for the task
now (the `batch_receipts` list in its QA input), so a receipt recorded after the worker wrote its
checklist meets a criterion that asks for it.

The receipt validates the ledger against the same rule, and so does
`cas qa ledger check <path> --task <walk task>` before publishing: its
`production_walk` diagnostic carries the refusal the receipt would return,
including `QA_BATCH_LEDGER_FAIL_CELLS` for a ledger that records any FAIL cell
beside its PASS rows and `PRODUCTION_BATCH_QA_BUILD_MISMATCH` for a ledger that
covers a deferred rendered delivery but names no `build:`.
`cas qa ledger init --task <walk task>`, run in a checkout of the candidate,
prints the same fields (`production_walk` with `--json`).
A walk of the same source stays valid when the production branch moves after
it, as long as no rendered path differs between the walked base and the
current one; otherwise the refusal lists them as `drifted_paths`. Recording a
candidate that production has moved past also refuses when the journey registry
or its family files differ, because the walk's journeys came from the registry it saw.
A ledger whose `build:` is an earlier commit of the candidate stays valid on the
same terms: no rendered path and no committed asset differ between that build and
the candidate, and the receipt records the walk as carried (`built_sha`).
Otherwise the refusal is `PRODUCTION_BATCH_QA_BUILD_MISMATCH` with `walked_build`
and `drifted_paths`.

After an evidence-only `request_changes` and restart, the active anchor may
be empty while the delivery remains in recorded history. Receipt recording,
status and close use the latest historical anchor in that case. An active
anchor always takes precedence; an invalid active or latest historical anchor
does not fall back to older records or a mutable branch tip. All staging,
target, independent-recorder and published-ledger checks still apply. Close
recovery supplies `commit_receipt` naming that exact historical anchor; a later
integrated correction cannot inherit its approval without a new active parked
anchor and matching QA. This
recovers delivery identity for QA; it does not restore declined merge authority
or clear deferred evidence without its receipt or passed independent round.

If a shipped historical or conflict-recovered task has lost its usable anchor
and implementer, a live registered supervisor can bind its integrated identity
before recording the batch receipt:

```json
{
  "action": "recover_delivery",
  "id": "cas-a123",
  "commit_receipt": "<integrated task commit>",
  "reason": "Inspected the released task and its integrated content"
}
```

The runtime verifies nonempty UTF-8 ledger bytes against the published
artifact's size and SHA-256. It stores an immutable receipt with project,
recorder, time, staging commit, ledger binding and deduplicated task anchors.
`task_ids` is the supervisor's PASS attestation; the runtime does not infer a
deployed walkthrough from Git ancestry or parse PASS claims from ledger prose.
Supply 1 to 500 entries per receipt; duplicate IDs collapse. Larger batches
can use multiple receipts.

Each listed task can then close without a per-task `qa-bundle:` note. `verification action=qa_status task_id=<id>`
shows its valid batch receipt, and task notes retain the receipt citation.
Keep the published ledger file available and unchanged for subsequent closes.
When a valid batch receipt or covering passed independent QA round already
reviews the delivery, close uses that review's canonical evidence rather than
rechecking the producer ledger against a newer matrix grammar. Historical
producer evidence stays unchanged. Without valid coverage, existing producer
ledgers still undergo the current format check before verification dispatch.
Changed ledger bytes, a new delivery anchor, a different project, a target
that does not contain reviewed staging, or an omitted task cannot reuse it. Corrections require a new
published ledger and receipt; existing receipts cannot be edited.

Batch receipts and deferred obligations are local project records in
`.cas/cas.db` (migration 276). They do not create a cloud synchronization lane.

A successor supervisor's startup recovery list spans all review tiers, rather
than only release-owned Tier 1 deliveries. Each integrated, content-preserved
project delivery without a live review or adverse verdict shows its current
hold and a close action. Tier 0 still passes mechanical gates; dedicated
reviews retain their own verdicts, and Tier 2 still needs an adversarial probe.
Close rechecks these gates; appearing in recovery never approves or closes a delivery.
Unreadable verification metadata skips and reports that row while preserving
the other recovery actions and the inherited supervisor handoff.

Deliberate depth=light, rapid-response sampling and Tier 0 exemptions use green lane CI plus the green frozen-train run. Pending or rejected reviews retain their authority. Missing lane CI is named separately from a missing required review.
