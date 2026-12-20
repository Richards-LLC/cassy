# Recovery — Rejections and Interrupted Work

Read for a rejection, blocked work, interruption or branch transition. Fix close
refusals silently unless the refusal calls for supervisor action.

## Repair after rejection

When a verifier rejection or `request_changes` returns a task:

1. **Fix the class, not only the cited lines.** Read the full affected flow
   (neighbouring branches, callers, reverse transitions and guards) and fix every
   instance of the defect class in one repair.
2. **After a 2nd same-file rejection, write `FLOW.md` before re-park.** When two
   or more distinct rejections record blocking findings in the same file,
   `task action=close` refuses to re-park until `FLOW.md` exists in the task's
   artifacts directory with a populated markdown table mapping outcomes ×
   required result × code line:
   `| Outcome | Required result | Code line |`. The verifier dispatch receives
   and checks `FLOW.md`.
3. Commit, push (unless `delivery_mode=local_merge`) and close again; a new
   source commit is required before re-review.

## MERGE REQUIRED

1. The supervisor owns the merge venue, so never open or merge a PR yourself.
   Fix what the exact error names; never bypass close with `status=closed` or
   an invented verification record.

### While the merge is pending

- Wait on an event reminder, never a timed poll. For `local_merge`, one
  `branch_contained_in` reminder for the delivered SHA and target is that event.
- Check ancestry (`git merge-base --is-ancestor <tip> <target>`) once per
  supervisor message, never in a self-reminder loop.
- When the supervisor says it owns the merge, cancel reminders
  (`coordination action=remind_cancel`) and stay idle until it messages you.

## Queued successor and branch reuse

Cassy may already have started a queued successor on its task branch; continue
it. [Checkpoint](#checkpoint) dirty work before changing history. Merge the target
into a parked delivery or a branch with an active completion receipt or review;
never rebase those reviewed tips. A pushed checkpoint on an owned InProgress
task is not a park, even when commit-time branch/anchor capture exists. After an
explicit supervisor sync request, checkpoint first, rebase onto its named target,
and push with `--force-with-lease=refs/heads/<branch>:<observed-checkpoint-sha>`.
A fresh task whose checkout still holds an earlier PR starts on
`factory/<name>-<task>` from the target and leaves the earlier branch alone.

## Blockers and review waits

1. When required supervisor review or approval prevents progress, note the blocker
   and set `task action=update id=<task-id> status=blocked`. Send one
   `coordination action=message target=supervisor task_id=<task-id> blocker=true summary="Review required" message="..."`
   with the return contract and omit `kind`.
2. Wait for the reply and record its decision. For approved work in the same
   scope, run `task action=start id=<task-id>` directly from Blocked. This preserves
   existing exact delivery and verification proof. Keep supplemental findings in
   progress notes. For changes to reviewed scope or proof, ask the supervisor to
   recover that proof cycle before editing. Mark unobserved model action NOT VERIFIED.

## Verification-required close

The refusal says whether Cassy already delivered the dispatch; send only the
blocker it names, if any. To wait, set `status=blocked` with exactly this
blocker note, which stays quiet (any other text wakes the supervisor as a real
blocker):
`Verification required: exact dispatch <dispatch-id> must record a verdict before close.`
Start no other task meanwhile; after five minutes without a needed response,
read task state and send one follow-up.

## Universal denial or connectivity failure

If every MCP call is denied or fails, keep the error, inspect `.mcp.json` and the
`cas serve` process, and report it; a stale runtime may need a respawn. Never
edit SQLite or change identity or environment to bypass a denial. A recurring
"fixed" CAS bug is a runtime/source mismatch to report before filing a
duplicate.

## Interrupted assignment or checkout

- Reassignment or stand-down: checkpoint authorized work, push unless
  local_merge, note done and remaining work with the SHA, and stop editing.
- Conflict: checkpoint before rebasing onto the supervisor's named branch;
  resolve owned conflicts and escalate unowned ones with files and hashes.
- Failure outside your diff: run the same check on the base when permitted and
  report which side failed. Rust checks/tests follow [discipline.md](discipline.md).
- Missing submodule: inspect the main checkout's copy first; never silently
  change dependencies.

## Checkpoint

At 80% context or the harness compaction warning, commit and push unless the
delivery mode is `local_merge`. Write `HANDOFF.md` under the task's artifacts
directory named in the assignment brief. Send one message with the return contract
using `coordination action=message target=supervisor kind=respawn task_id=<task-id> summary=Checkpoint message="<return contract>"`.
The message queues a recycle with the same launch settings and task binding.
