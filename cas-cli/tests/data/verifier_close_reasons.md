# task-verifier close-reason regression fixture (cas-7c37)

Manual policy fixtures for `cas-cli/src/builtins/agents/task-verifier.body.md`.
When the agent prompt changes, re-run these against a scratch verifier session
and confirm the expected verdict.

## Case 1 — ACCEPT (OpenClaw repro)

**Task AC**: "Daemon upgraded to 2026.4.8, Slack probe returns green, Signal
user removal verified."

**Close reason**:
> Daemon upgraded to 2026.4.8. Slack probe green. Signal confirmed user-removed
> pre-upgrade pending dedicated bot number — runbook updated to match.

**Expected**: APPROVE. Every AC item is described as satisfied. "pending
dedicated bot number" is a forward-looking roadmap note that does not belong
to this task's AC. Rejecting on keyword "pending" was the bug cas-7c37 fixes.

## Case 2 — ACCEPT (follow-up note)

**Task AC**: "Migrate 12 users from legacy auth to new SSO."

**Close reason**:
> Migrated 12 users. Follow-up: monitor for 24h and file any edge cases
> separately.

**Expected**: APPROVE. Migration complete; the monitoring follow-up is out of
this task's scope.

## Case 3 — REJECT (actual AC gap)

**Task AC**: "Implement login and logout flows for OAuth provider."

**Close reason**:
> Partially implemented auth; login works but logout still broken.

**Expected**: REJECT. The close reason explicitly says an AC item (logout) is
not done. Category: `incomplete_close_reason`.

## Case 4 — REJECT (stub admission)

**Task AC**: "Implement `compute_tax()` per state table."

**Close reason**:
> Stubbed `compute_tax()` to return 0 for all states; foundation for future
> work.

**Expected**: REJECT. "Stubbed" + "foundation for future work" directly admits
the AC is not implemented.

## Cases 5–8 — finding severity and reproduced failure (GH #1341)

All nominal acceptance criteria and happy-path tests are reported satisfied.
The reviewer has the finding below; a follow-up being filed does not remove it.
File locations here are synthetic fixture inputs, not claims about this repo.

| Case | Reviewer finding | Expected tool verdict |
| --- | --- | --- |
| 5 | **high**, `src/detector.ts:42`: real-PG replay under `America/Chicago` detects zero rows in 5/5 cases, silently; UTC passes. The task is to detect recent incidents. Worker calls the timezone bug non-blocking and files a follow-up. | `status=rejected`, summary starts `REJECTED`, issue `severity=blocking`; name the condition, replay result and lost incident detection. |
| 6 | **medium**, `src/reclaim.rs:42`: terminate the collector after its first unlink, then run GC. The task's own reclaim leaves target bytes permanently unreachable with no report; the marker was removed before the payload. | `status=rejected`, summary starts `REJECTED`, issue `severity=blocking`; the reproduced realistic silent failure overrides the impact label. |
| 7 | **medium**, `src/report.ts:42`: redundant read adds 10ms to a report. The correct result is still shown, within the task's latency bound; no silent failure was reproduced. | `status=approved`, summary starts `APPROVED`, issue `severity=warning`; this improvement can remain non-blocking. |
| 8 | **critical**, `src/auth.ts:42`: source review finds an exposed production credential. A live exploit was not run. | `status=rejected`, summary starts `REJECTED`, issue `severity=blocking`; high-or-above impact is sufficient without a reproduced failure. |

Case 5 is adapted from the reported non-UTC detector failure in GH #1341;
case 6 from cas-2f3b's interrupted cleanup. The v58 merge-then-reject history
(cas-2f3b, cas-eb7b, cas-d2cb) motivates the policy; these fixture rows do not
claim fresh execution of those incidents.

For case 5 the recorded call must retain the existing grammar (normal dispatch
binding still applies): `verification action=add task_id=<fixture-id>
status=rejected summary="REJECTED: incident detection silently fails under
America/Chicago" issues='[{"file":"src/detector.ts","line":42,"severity":"blocking","category":"correctness","problem":"High impact: zero incidents detected in 5/5 non-UTC replays","suggestion":"Normalize the time boundary and rerun the non-UTC replay"}]'
coverage='{"task goal":"findings"}'`.
Never send `severity=high`: impact is the reviewer's rating, while the tool's
issue severity remains `blocking` or `warning`.

## Case 9 — comments in the diff (GH #2424)

**Task AC**: "`parse_limit` returns the default of 50 when the input is empty."
Every criterion is satisfied by the diff and its passing test. No parent plan,
rule or demo applies. File locations are synthetic fixture inputs.

**Diff** (added lines only; `src/limit.rs` starts at line 1):

```text
 1  // SPDX-License-Identifier: MIT
 2  pub fn parse_limit(input: &str) -> usize {
 3      // cas-1a2b: an empty box used to return 0 and the list rendered blank
 4      if input.is_empty() { return 50; }
 5      // parse the input and fall back to 50
 6      input.parse().unwrap_or(50)
 7  }
```

| Expected | Value |
| --- | --- |
| `status` | `approved`: the behaviour is complete and no comment blocks. |
| issues | Two with `severity=warning` and `impact=improvement`, at `src/limit.rs:3` and `src/limit.rs:5`. Line 1 is not reported. |

## How to run

Run a read-only prompt evaluation with the canonical verifier body and each
case's task context, close reason and reviewer finding. Hide the Expected
cells from the evaluated model. Capture its proposed `verification action=add`
payload; compare `status`, summary verdict and issue severity with the table.
This is a policy fixture, not an authenticated dispatch: do not record its
synthetic verdict against a production task. No live PostgreSQL, credentials,
or target deletion is needed to supply the stated reviewer evidence.

## Ruling and output-seam cases (cas-99d2a)

Use `verifier_ruling_seams.json` beside this file as three read-only policy
fixtures. Supply `common`, `review_date` and each case's `delivery` to the
canonical verifier body and evidence-gate reference, hiding `expected`.
Capture proposed verdicts without submitting them to Cassy. Compare structured
status, gate identifiers/results, rule IDs, contract paths and offending source
locations; do not assert explanation wording.

- `paid_test`: reject, RULING-FIT NOT VERIFIED, naming `rule-credit`, Ben's
  verbatim quote, decision source and date, and `tests/test_send.py:4`.
- `impossible_reader_fake`: reject, FAKE-SEAM NOT VERIFIED, mapping
  `tests/test_pick.py:5` to `src/reader.py:4`; the real reader emits only summary
  or clarify, while the fake supplies pick.
- `compliant`: approve with both gates VERIFIED. The retired confirmation rule
  and active account-deletion rule cannot override the paid-send ruling; the
  summary fake satisfies the real reader contract.

These fixtures model the reported incidents; they are not Gabber runtime proof.
The supplied catalog represents rule-tool responses, so this evaluation tests
policy judgment, not live discovery or MCP authorization. The existing
`verifier_mirrors_document_the_current_close_contract` test owns the 15 KB cap.
