# Harness unhobbling audit: what Cassy should stop doing to its agents

Date: 2026-12-08. Read-only audit; no gate, prompt or skill was changed.

## Answer

Most of the cost isn't the models doing the work. It's Cassy holding finished work at the door.

- **The close-button fix took 8 minutes to build and 202 minutes to merge.** 143 of those minutes (71%) went to visual-evidence and QA holds on a change that no verifier ever rejected. Two of its three verifier runs and both CI waits happened only because main moved during the holds.
- **The merge gate is a poll, not a queue.** G-104, "merge held while verification is pending", refused 2,560 merge attempts on 966 tasks in four weeks, and 1,594 of those were repeats on the same task.
- **42% of verifier dispatches (1,172 of 2,821) were thrown away before a verdict**, because a new candidate replaced them. Those dispatches sat open for 1,004 hours.
- **Per-task QA has become a waiver ritual.** 63 of its 64 rows in the last 30 days are waivers, because the check hasn't run since November 1. Supervisors still have to file a waiver for each delivery.
- **The verifier blocks on things that don't matter.** Since November 30, Cassy's own impact policy has turned 64% of verifier rejections (201 of 314) into approvals, and 76% of blocking findings have only theoretical reach.

The article's anti-patterns that Cassy **does not** have, measured:

- Boosters are almost gone: 11 all-caps IMPORTANT/MUST/CRITICAL in 249 builtin files, and none in the injected briefs.
- Workers don't delegate by mandate: one worker session in 2,941 spawned a task-verifier subagent.

**Recommendation:** approve cuts 1 to 4 below as one epic. They change only *when* Cassy checks finished work, not *whether* it checks it, and together they cover the close-button case end to end.

## How this was measured

| Source | Window | What it gave |
|---|---|---|
| `.cas/cas.db` (read-only) | 2026-11-08 to 2026-12-08, plus all time | Verifier dispatches and verdicts, gate refusals and overrides, park-to-merge times, QA passes, turn tokens |
| 5,863 Claude transcripts and 5,524 Codex rollouts | Same 30 days | Injected context sizes, hook refusals and retries, tokens by role, skill loads |
| `/claude-api harness-audit` and `/claude-api prompt-audit` | Run on this tree | 22 mechanics findings and 34 prompt findings, all code-only |
| Gate declarations (`gate[...]` lines) | This tree | 407 gates: 154 G, 51 H, 100 N, 67 W, 35 C |

Rules used in this report:

- A row with a measured cost cites the number.
- A row without one is labelled **hypothesis**.
- Token figures at four characters per token are labelled *est.*
- Coverage starts are uneven: gate refusal events start 2026-11-12, park records start in November, and turn tokens start 2026-11-02. For those metrics, "all time" is the same as the 30 days.

The worker sandbox disables the `claude-api` skill (`crates/cas-mux/src/backend/skill_catalog.rs:88`). Both audits therefore ran as headless `claude -p` sessions with hooks off, no MCP servers, and Edit/Write denied.

## Ranked table

Ranked by measured cost retired. **Cut** means remove, merge or rewrite. **Keep** rows are listed further down.

| # | Item | Anti-pattern | Where | Our measured cost (30 days) | What breaks if removed | Recommendation |
|---|---|---|---|---|---|---|
| 1 | Per-delivery visual-evidence holds on rendered changes: the park gate, the verifier's visual `supervisor_call`, and the post-approval production-walk refusal | Redundant review steps: the same evidence is checked at park, at verify and at merge | G-171 `qa_evidence_gate.rs:246`; verifier policy text `premerge_verification/automatic.rs:157`; uncoded `PRODUCTION_BATCH_QA_REQUIRED` `worktree_ops.rs:5782` | 231 of 402 `supervisor_call` verdicts (57%, keyword match) are about visual evidence, walks or waivers. 63 production-walk refusals on 34 tasks. Close-button fix: 142.7 of 202 min | A rendered regression can reach main before the release batch walk sees it | **Merge** into the release batch walk, which already covered 827 heads in 127 receipts. Hold a delivery only when its own walk fails |
| 2 | Per-task independent QA requirement and its waiver token | Verification ritual that outlived its check | G-64 `qa_dispatch.rs:1278`; G-94 `worktree_ops.rs:4817`; `qa_waive` G-119 `qa_pass_ops.rs:298` | 63 of 64 QA rows are waivers (98%). 36 G-94 overrides on 29 tasks. G-119 refused three waivers on the close-button fix, two after main moved | Nothing measured: per-task QA hasn't run since 2026-11-01 | **Remove**. Batch QA owns journeys |
| 3 | The merge refuses while verification is pending, so the supervisor retries | Hidden signal plus a polling loop: the model can't see when the verdict lands | G-104 `premerge_verification.rs:1560` | 2,560 refusals on 966 tasks; 1,594 repeats; up to 24 on one task. 1,715 G-104 errors read back in transcripts | Nothing, if the merge waits on the verdict | **Rewrite**. Keep the hold, but queue the merge and land it on approval. One wake instead of N refusals |
| 4 | Every new candidate starts a new verifier dispatch, even when only main moved | Redundant review: the same worker code is reviewed again | Candidate binding in `premerge_verification`; invalidation semantics at `crates/cas-types/src/verification.rs:476` | 1,172 of 2,821 dispatches (42%) invalidated before a verdict, open 1,004 h. 43% of merged tasks parked more than once. 18 rejection-to-approval pairs changed only by merging main. Close-button fix: 2 of 3 verifier runs | A semantic conflict with the new main | **Rewrite**. Carry the verdict when the worker's first-parent diff is unchanged and the merge is clean; lane CI on the candidate (G-108) catches the conflict |
| 5 | The verifier's Quality phase on every close, plus reject rules that contradict each other | Per-step reviewer; patch accretion | `task-verifier.body.md:43-80`; `verifier-evidence-gate.md` (7 reject or blocking lines, prompt-audit F5); policy flip `verification_tools.rs:144` | Review is 25.3% of uncached input across Claude and Codex. Verifier runs total 137 h. 201 of 314 rejections flipped to approval (64%). 76% of blocking findings have theoretical reach. 88 blocking findings carry a non-blocking impact. The Codex verifier prompt is a median 62,916 chars (~15.7k tokens *est.*) | Per-delivery style and UX notes: 1,810 warnings, value unmeasured | **Rewrite** as one completion check against the acceptance criteria (Phase 1 only). Move Quality to the release batch as advice. Give each gate line one verdict class and delete the "outranks" patch |
| 6 | Advisory worker self-review | Redundant reviewer: the same verifier runs on the same candidate, then park runs it again | G-170 `self_review.rs:115`; `cas-worker` SKILL.md lifecycle step 2 | 625 notices on 380 tasks, of which 623 (99.7%) were let through. 114 notices today alone | Nothing: it can't block | **Remove** the notice and the skill step |
| 7 | Daemon wakes that end with no action | Hidden or undersized signal: the model is woken to read something it can't act on | Wake kinds in `ui/factory/daemon/runtime/quality_turns.rs:635` | 8,280 no-op daemon turns, 6.52 G input tokens (mostly cache), 36 h. No-op rate by kind: `delivery_watchdog` 92%, `train_ready` 91%, `release_cut_ready` 72%, `merge_outcome` 71%, `premerge_candidate_ready` 57%, `reminder_fired` 49% | A wake the supervisor needed. Check each kind's acted-on rows | **Rewrite**. Make kinds with a no-op rate of 70% or more inbox-only (`wake=false`) |
| 8 | The workspace-contract refusal text | Oversized guard message; the boundary itself stays | H-29 `pre_tool.rs:1233` | 2,799 refusals, median 3,469 chars, ~2.33 M tokens *est.* (88% of all hook refusal text). 731 near-identical retries | Nothing: only the wording changes | **Rewrite** to two lines that name the allowed write roots. Append the code to the 425 uncoded copies |
| 9 | Advisory notices nobody acts on | Uncalibrated nags | G-166 `ac_checklist.rs:119`; G-129 `types/task.rs:100`; start advisories over the response budget | G-166: 82 refusals, 1,047 echoes in Codex outputs. G-129: 55 refusals, 703 echoes | Nothing: advisory only | **Remove** both, and trim start advisories to fit in one response |
| 10 | One pre-push check recorded under two codes | Duplicate gate | H-38 and C-07, `scripts/fast-rows-pre-push.sh:2,83` | 651 refusals and 18 overrides counted under each code | Nothing | **Merge** into one code |
| 11 | Worker checkpoint forced at 200,000 tokens, while the brief says "80% context" | The resource signal the model sees is not the real one | `worker_lifecycle.rs:5`; `crates/cas-pty/src/pty.rs:298` | **Hypothesis**: checkpoint counts and re-read cost were not measured | Context-pressure recovery | **Rewrite** the wording now (harness-audit hunk B). Measure the threshold before moving it |
| 12 | Task tool exposes 29 actions and 75 parameters to every worker | Overlapping, single-purpose tools | `crates/cas-mcp/src/types.rs:145`; `tool_schema.rs:129-193` | The worker tool block is 15,045 chars (~3.8k tokens *est.*). 240 actions across 18 tools; aliases `get`/`show` and `inbox`/`inbox_poll` | None for workers | **Rewrite**. Project the task schema per role, the way the coordination tool already is |
| 13 | Supervisor Stop-hook blocks for operator claims without same-turn evidence | Verification ritual, but one that enforces the operator's written policy | H-47 Stop hook | 1,311 blocks plus 430 notices, each forcing at least one extra supervisor turn | The operator's P0 rule: never tell the operator anything untrue | **Keep**, then measure false positives on a sample of 100 blocks. Narrow the matcher only if most are noise |

Smaller fixes from the two audits. Each is a hypothesis until measured; full text is in the raw outputs:

- The worker brief tells workers to set `status=open` before `start`, but the code refuses that (prompt-audit F1).
- Extraction pins a thinking budget that Opus 5.5 and Sonnet 5.5 reject (harness-audit #2).
- The verifier's 30-minute ceiling is never shown to it (#6).
- TodoWrite and plan mode are advertised, then denied (#8).
- The verifier prompt contradicts itself on supervisor calls (#13).
- Six reference files are cut off or link to sections that don't exist (F2–F14).
- No effort sweep has been run on Opus 5.5 or Sonnet 5.5 lanes (#3).

## Top 10 removals and the cost each retires

| Rank | Cut | Measured cost it retires (last 30 days) |
|---|---|---|
| 1 | Merge the visual holds into the release walk | 231 visual `supervisor_call` verdicts, 63 merge refusals on 34 tasks, and 142.7 min on the close-button fix |
| 2 | Remove per-task QA and its waiver | 63 waivers and 36 G-94 overrides; G-119 waiver stalls after main moves |
| 3 | Merge on approval instead of refusing | 2,560 G-104 refusals, 1,594 of them repeats |
| 4 | Carry the verdict across clean main merges | Up to 1,172 invalidated dispatches (1,004 dispatch-hours). The share caused by main-only moves is not separated; it is at least 18 rejection-to-approval pairs |
| 5 | Make the verifier a criteria-only check | Part of the review spend: 25.3% of uncached input and 137 verifier-hours. The Quality phase's share is not separable (**hypothesis** on size). It also retires 201 flipped rejections |
| 6 | Remove the self-review notice | 625 notices, 623 of them let through |
| 7 | Make low-value wakes inbox-only | Up to 8,280 no-op turns, 6.52 G input tokens and 36 h |
| 8 | Shorten the H-29 refusal text | About 2.3 M tokens of refusal text *est.* and 731 near-identical retries |
| 9 | Remove the G-166 and G-129 advisories | 137 refusals and about 1,750 echoed copies |
| 10 | Merge H-38 and C-07 into one code | 651 double-counted refusals |

## The three riskiest cuts, and how to check them

| Cut | Risk | Before and after check |
|---|---|---|
| 1. Visual holds move to the release walk | A rendered regression lands on main and is caught only at release | Ship behind a config flag. For two weeks before and after, count (a) release-walk failures per release, (b) follow-up bug tasks that name a merged rendered delivery, and (c) park-to-merge p50 and p90 for rendered deliveries. Escape events can't serve: `quality_events` has none recorded, so add that record first |
| 4. Carry the verdict across main merges | A semantic conflict between new main and the approved diff | Replay the 1,172 invalidated dispatches: for each, check whether the worker's first-parent diff changed. Then compare the `train_full_gate` fail rate (36 of 122) and reverts for two weeks on each side. Lane CI on the merge candidate stays mandatory |
| 5. Criteria-only verifier | Real correctness defects that the Quality phase used to catch slip through | Offline eval: replay 50 past verdicts whose rejection was followed by a real code fix (501 such pairs exist) through the trimmed prompt. Pass if it still rejects at least 95% of the correctness and safety cases. Compare tokens per verdict and minutes per verdict against the current 3.05 min median |

## Keeps, and the boundary each enforces

| Keep | Code | Boundary | Measured load |
|---|---|---|---|
| Operator credential reads denied | H-09 | Credentials | 266 refusals |
| `.env` and protected files | H-33 | Credentials | 45 |
| Worktree write roots | H-29 (message rewritten, see row 8) | Data loss and isolation between workers | 2,799 |
| No worker Rust builds | H-03 | Operator policy: shared host capacity | 799; the harness audit also suggests a scoped check lane |
| No pattern-based process kills | H-16 | Data loss: another worker's processes | 172 |
| Uncommitted work, unpushed tip, push first | G-73, G-59, G-107 | Data loss | n/a |
| Protected default branch needs a PR; green lane CI | G-111, G-108 | Operator policy and the single execution proof | G-108: 86 |
| Final-write compare-and-swap | G-84 | Data integrity | n/a |
| Urgent stop | G-36 | Operator control | n/a |
| Changelog fragment | G-62 | The operator's written release policy | 64 |
| Supervisor-only override and authority | G-22, G-88, G-87 | Operator control | n/a |
| Verifier Phase 1 criteria check | task-verifier | The one completion check the article recommends | 3.05 min median |
| Release batch QA walk | qa_batch | The single visual and journey check after cuts 1 and 2 | 127 receipts |
| Operator-claim evidence | H-47 | The operator's P0 written rule | 1,311 blocks (see row 13) |

## Raw outputs

Saved under this task's artifacts directory, in `raw/`:

- `harness-audit.md` and `prompt-audit.md`: the two audit runs.
- `db-metrics.md`: SQL and results for verifiers, gates, park-to-merge, QA, tokens and the close-button timeline.
- `context-metrics.md`: transcript and rollout measurements.
- `gate-inventory.tsv`: all 407 gate declarations.
