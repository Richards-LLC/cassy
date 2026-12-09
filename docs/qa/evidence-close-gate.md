# QA evidence bundle at close (design, cas-0cd5)

For the opt-in `qa.mode=batch` staging-ledger workflow, see [batch QA](batch-qa.md).

Status: draft for supervisor approval, 2026-09-23.

## Problem

Historical source snapshot below. Current lifecycle: the merge verdict closes
or reopens a parked task; workers do not close it again after the merge.

Customers keep receiving deliveries whose bugs anyone would spot by opening
the product. The `cas-qa-craft` skill asks the implementer to run the
product and keep evidence, but nothing enforces it. Code facts:

- `close_ops.rs` never reads `demo_statement`.
- On the push-branch path, the worker's first close goes straight to the
  factory merge gate (`close_ops.rs:4752`) and is parked as
  `AwaitingMerge` (`park_task_awaiting_merge`, `close_ops.rs:3501`). No
  earlier check asks for evidence. The pre-park checks (blockers, override,
  receipts, tmpfs citation, pending dispatch, halt, repo resolution; lines
  3990–4741) are all about identity and state.
- The only evidence-bearing close checks are the risk proofs
  (`validate_risk_close_proofs_with_base_and_target_and_cache`, called at
  `close_ops.rs:6235`). They run on the post-merge re-close, after the
  task-verifier's verdict. By then the supervisor has merged and cas-619f's
  independent QA pass has been dispatched.

So an implementer can park, and get an independent reviewer spawned, for a
user-facing change they never ran.

## Decision summary

| Question | Decision |
| --- | --- |
| What is required | The cas-c3b8 bundle, contract v1 (`~/.cas/artifacts/cas-c3b8/bundle-contract.md`). This is a `bundle.json` manifest plus its files, under `<artifacts_root>/<project-key>/<task-id>/`, cited by a `platform_proof` note `qa-bundle: <abs>/bundle.json`. |
| Who must produce it | The implementer, for a delivery that is **web user-facing** (see Eligibility). |
| Where it is enforced | **Before the merge gate** in `cas_task_close_with_completion`, after repo and branch resolution (`~4745`). It runs on every close attempt until the task closes, so the first close cannot park and Cassy's post-merge completion cannot finish without a valid bundle for the delivered head. |
| Staleness | Every listed file's mtime and `created_at` must be later than the delivered head's committer time, or the execution revision's time for a verified documentation-only rebind. `head_sha` must equal the delivered head, be a descendant of it, or precede it through that rebind. The existing product/QA-input classifier must prove the rebind. When the configured journey registry changes, `qa_impact::analyze` must select the same journey IDs, statuses and invariants (IDs, statements and checks) for the delivery's attributed files at both revisions. Coverage-neutral bug metadata or unrelated journey edits may reuse proof; changed coverage refuses and names the affected journeys/invariants. Close preserves the manifest and records both full SHAs and changed paths in task notes. Product, legacy catalog or QA-tool input changes still refuse reuse; unreadable post-check diffs report a read failure. |
| Trace proof | Parsed natively from `trace.zip`'s `test.trace`. It needs ≥1 passing `Expect "` step and no failed `Expect "` step. `trace-actions.txt` must list at least one `Expect "` line. No `npx` runs in the close path. |
| Skip markers | Any delivery that **adds** `test.fixme`, `test.skip` or `.only` markers to a JS/TS test file is rejected, whether or not it is user-facing. A marker is allowed when its line or the line above carries `cas-allow-skip: <reason>`. This is the healer finding from cas-d7b7. |
| Bypass | `supervisor_override=true` with a non-empty reason from a live supervisor (the existing mechanism). It is logged as a `✅ DECISION` note that names the gate. |
| Config | `qa.evidence_gate` (bool, default `true`) in cas-619f's `[qa]` section. |

### Batch park: rendered surfaces (G-171)

In `qa.mode=batch`, a rendered change, including a rendered fast-lane delivery,
needs visual evidence before park. Only the journey walk is deferred. A change
is rendered when its own diff touches a style or template file (CSS, HTML,
Vue, Svelte, email or view templates) or a `qa.user_facing_paths` file outside
`qa.api_paths`, unless a configured `!glob` excludes it; backend code that a catalog journey reaches, API-only and
demo-only changes owe none. The pre-merge verifier reads the same
classification as `qa.rendered_surface`. A strict worker sweep satisfies it, as
do committed image artifacts that a task note cites beside the exact delivered
SHA, published after that commit. An explicit project `qa.evidence_gate=false`
opts out. Otherwise only a logged supervisor waiver can waive the check for the
exact delivery.

Serve the exact build, including its `RECEIPT.json`, from one local HTTP
origin. For Cassy, the exact-revision candidate builder packages the receipt
and the Commander assets verified against the candidate binary in `web/`.
Serve that directory on loopback and sweep `/commander/`. The sweep's
`--strict --require-build` reads the receipt and hashes the entry document
and main module loaded by Chromium. `build.revision` must name the delivered
SHA, `build.sha256` identifies the candidate, and `observedAssets` must match
`build.assets`. The worker can report pre-existing findings by sweeping the
same pages from the measured delivery base into `visual-qa-baseline/`.

In `LEDGER.md`, use the captured URL's path (including query and fragment, if
present) as the cell name. For a journey state append the state in brackets, for example
`/commander/ [ranking expanded]`. A PASS or FAIL row must cite the PNG for
that cell from `visual-qa/`. Park verifies the capture hash and decodes the
image, then publishes the ledger, cited PNG and accepted run report(s) at
their task-relative paths. An all-NOT-EXERCISED ledger is not enough.

Independent reviewer bundles use the separate `qa-review-bundle:` citation on
the delivery task. Producer close resolves only `qa-bundle:` evidence; the
reviewer's QA record retains its own ledger and bundle regardless of which
task artifacts root holds them. Historical independent-round notes using the
older marker remain reviewer evidence and cannot shadow a producer citation.

## Portable published bundles

`artifact action=publish task_id=<task> path=<...>/bundle.json` preserves the
manifest artifact and publishes a companion archive containing the files it
references, including comparison captures. A reserved `QA_EVIDENCE_PROOF:`
receipt binds the original citation, manifest digest and closure artifact.
When the cited host path is missing, close fetches the closure by artifact id
into the receiving host's task directory. No manual fetch is required.

Restoration checks the published size/digest, rejects escaping paths, links,
special files and duplicate entries, caps expanded bytes and file count, and
preserves original file mtimes. The existing task/head, producer, freshness,
trace, visual and journey checks then run against the restored files.
A pre-existing manifest-only publication needs republishing while its source
files are available to create the closure; a manifest alone cannot recover
unpublished evidence. The closure has the same 25 MiB expanded-byte ceiling as
an individual artifact, and at most 2048 files.

## Loaded-proof receipt grammar (risk=concurrency)

When the existing risk close gate requires loaded execution, submit
`task action=notes id=<task-id> note_type=loaded_proof` with this single-line body,
replacing the target with the complete target actually exercised:

```text
LOADED_PROOF: target=explicit non-Rust (vitest src/example.test.ts + jest tests/example.test.js) parallelism=16 loops=3 result=PASS
```

The four parsed fields are target, parallelism, loops and result. Structured
whole-target scopes are `target=whole`, `target=entire` and `target=full`, with
an optional `target` word after the scope. Non-Rust scopes use
`target=explicit non-Rust (...)`, or the explicitly supported runner forms
`target=vitest ...`, `target=jest ...`, `target=pytest ...` and `target=go test ...`.
A Rust module/test-filter `target=` value does not prove whole-target scope;
other non-Rust runners use the explicit non-Rust form. Existing prose such as
`non-Rust target: pnpm test` and `whole/entire/full target` remain accepted.
For a non-Rust harness, record 16 actual concurrent processes/workers as
`parallelism=16` or `concurrency=16`; `-j16`, `-j 16`, `--jobs 16` and
`--jobs=16` also parse. These receipt spellings do not prescribe runner flags.
Record at least three loops/runs (`loops=3`, `3 runs`, `3x` or `-j16 x3`), and a passing
result (`result=PASS`, SUCCESS, exit 0 or status 0). An explicit failed result
or nonzero exit/status contradicts PASS and is refused. SHA and log are optional;
include the actual command, passed/failed counts and log path for review.

Each refusal lists `parsed=[...]` and `missing=[...]` for each typed note and
prints an accepted example. Repair one note so all four fields occur together;
partial notes cannot be combined. Counts bind to their own field: `parallelism=16 loops=2`
remains incomplete, and the 16 is never borrowed as a loop count. `xN` must directly
follow the parallelism token, as in `-j16 x3` or `--jobs 16 x3`; host names such as
`x64` and `x86_64` do not prove repetition. An explicit loop/run count below three
refuses the receipt even when a shorthand says otherwise. Prose such as
`16 jobs 3 loops` remains supported. No typed note reports all four fields missing.
The hook-installed worker guidance reaches the same grammar through
`cas-worker/references/close-gate.md`. Factory Rust loaded execution continues
to defer to supervisor assembly; this documents the existing gate without adding
another check or requiring a SHA.

## 1. Eligibility (shared with cas-619f)

The gate uses `qa_pass::user_facing_reasons(task, qa, changed_paths, journeys)`,
a flag-free predicate. The per-task independent QA pass that once shared it is
retired ([independent-qa-pass.md](independent-qa-pass.md)), so this gate no
longer shares the predicate with a second gate.

Shared rules, unchanged from cas-619f:

- **Never gated:** epics, `qa-pass` work items, labels alone, and a known
  diff made only of docs, tests, fixtures or CI (`is_non_surface_path`).
- **User-facing:** a surface path that touches a catalog journey
  (`scripts/journeys-for-diff.py --paths`), a surface path matching
  `qa.user_facing_paths`, or a `demo_statement`.

This gate adds one refinement, because the bundle is a Playwright artifact:

| Reason the delivery is user-facing | Evidence required |
| --- | --- |
| The diff renders a surface: a style or template file or a `user_facing_paths` match, outside `api_paths` (`qa_pass::owes_visual_evidence`) | The cas-c3b8 bundle (§2) |
| A journey reached only through non-rendered code, or `demo_statement`, with no rendered surface in the diff (for example a CLI change) | `<task>/LEDGER.md`: non-empty, fresher than the delivered head, with ≥1 row whose verdict is `PASS` and label is `real-build`. The contract says CLI-only cells produce no Playwright bundle (§2 of the contract). |
| …and the diff touches `qa.terminal_render_paths` outside interactive surfaces | Also a cas-cli-craft terminal-qa receipt: a `report.md` under `<task>/terminal-qa/` whose first line starts `terminal-qa: PASS` and which is fresher than the delivered head. |
| Interactive surfaces in `qa.terminal_interaction_paths` | The fresh real-build PASS ledger exercises the live TUI/PTY interaction; a command stdout capture is not required. Defaults cover factory UI, cas-pty and cas-mux input/PTY plumbing; mux pane rendering still requires a terminal receipt. |

Every changed surface path is classified independently. A factory input or
geometry change cannot exempt another CLI/output path in the same delivery.
The default output globs identify CLI, UI/TUI, terminal and doctor modules,
plus the cas-mux, ghostty_vt, ghostty_vt_sys and cas-diffs terminal crates;
a backend PDF/HTML renderer or a server debug-log edit is not terminal output
merely because its filename contains `render`, `output`, `theme` or `progress`.
The two historical default lists containing those broad filename guesses are
interpreted as the current terminal-context defaults. Custom configured paths
still declare terminal surfaces, and an empty list disables terminal receipts.
Matching CLI command paths and dedicated cas-mux drawing (`src/render.rs`,
`src/pane/style.rs` and `src/pane/snapshot.rs`) always require terminal-qa while
output checks are enabled, even if an interaction glob also matches or a stored
configuration retains older output globs. Mux input, PTY plumbing and the mixed
input/resize module `src/pane/mod.rs` retain the interaction ledger exemption. Other projects
can configure interaction globs for their TUI modules; an empty list restores
terminal-qa for all output matches. The ledger's freshness and real-build PASS
checks still apply, and web/journey bundles and skip-marker gates are unchanged.

A supervisor `qa_waive` bound to the exact delivered SHA satisfies the bundle,
ledger and terminal receipt requirements on worker park and Cassy's post-merge completion. The close
records the waiver, delivered SHA, supervisor and reason. It does not waive
unexplained test skip/focus markers; a waiver for another tip does not apply.

A fresh ledger may instead contain a deployed check with verdict `DEFERRED`,
label `deployed-verification`, and evidence cell
`deferred: deployed-verification owner=<registered supervisor id or unique name>`.
The close handler validates the owner's registered supervisor role and records
`POST-DEPLOY OBLIGATION` with the full delivered SHA, ledger path, row and owner.
The row remains deferred, never PASS. The delivery can park and close after its
ordinary merge gates without waiting for a deployed PASS. Terminal rendering
still requires its separate terminal-qa receipt unless explicitly waived.

Where the diff comes from:

- **First close** (not yet merged): `merge-base(parent, factory/<worker>)..factory/<worker>`.
- **Re-close:** cas-619f's `integrated_paths(repo, head, target)`, meaning the
  first merge on the ancestry path.
- When neither can be computed, the gate falls back to `demo_statement`
  only. That is conservative: it can demand a ledger, but never a bundle for
  an unknown diff.

The delivered head is `task.deliverables.factory_branch_anchor` when a
park recorded one. Otherwise it is the resolved `factory/<assignee>` tip,
or the commit receipt for a standalone task.

## 2. Bundle validation

The gate finds the citation first. The newest task note containing
`qa-bundle: <path>` gives the path, but citations under `independent-qa/` are
skipped. cas-619f cites each reviewer round on the same delivery task, and a
later round must never shadow the implementer's bundle. That path must canonicalise inside
`<artifacts_root>/<project-key>/<task-id>/`; a symlink escape fails, using the
`artifacts::paths` resolution. It must not be under `independent-qa/`,
because a reviewer's bundle is not the implementer's evidence. The check
does not look for a `platform_proof` token, because the existing
risk=platform check owns that token.

The close gate and PreToolUse workspace contract resolve the configured
artifact base and project namespace together. New evidence and repair hints
always use that writable namespace. Existing flat `<artifacts_root>/<task-id>/`
evidence remains readable. If an old flat citation names a missing file and
the same relative file exists in the scoped task directory, the gate validates
that scoped file without changing the task's historical notes. It still checks
containment, task and commit identity, freshness, and trace results. Existing
historical files, another project's citations and paths containing `..` are
never substituted.

Checks, in order. Each rejection names the failing key and the command
that produces it:

1. `bundle.json` parses, `schema == 1`, `task_id` equals the task, and
   `producer` is `cas-qa-craft` or `journey`.
2. Every key the contract marks "always" is present. This includes a
   `journey` bundle: its polish exemption covers the release evaluation, not
   a delivery close (supervisor decision). Each listed file exists
   inside the bundle directory, is a regular file, and is non-empty.
   `cells` and `polish_screenshots` each have ≥1 entry, and
   `polish_screenshots` has exactly the four
   `{light,dark}-{desktop,phone}` renders.
   Declared `files.pairs` is also validated. Its schema-1 `pairs.json` must
   match the bundle's task/head and use stable cell ids in `pairs[]` and
   `unpaired[]`. Each present side names a contained, nonempty PNG. Across
   both arrays, AFTER ids must contain every BEFORE id; extra AFTER cells
   pass, and an empty AFTER refuses when BEFORE exists. One refusal names
   all missing ids in sorted order. Blank/padded or duplicate per-side ids
   refuse. Baseline captures may predate the delivery; current captures and
   the pairs manifest retain freshness checks. Both PNG/JPG files and their
   SHA-256 digests are checked. Paired rows need both sides; unpaired rows need
   exactly one, and `pairs_status` must agree with the rows and findings.
   With `[qa.capture]` configured, a visual-change bundle must cite `files.pairs`
   or set `pairs_status: "unavailable"` with a one-line `pairs_reason` in the
   bundle. Unavailable with no cited pairs always satisfies this requirement;
   unconfigured projects receive an advisory. Produce evidence with
   `cas deliverable capture --task <id> --target <target> --side both`. Filenames alone do not declare
   a BEFORE/AFTER identity.

   Batch deferral, batch receipts and passed independent QA do not waive
   declared pair coverage. Only an exact-tip recorded `qa_waive` or a live
   supervisor's recorded `supervisor_override` bypasses that comparison.
3. **Staleness.** `created_at` and every file's mtime are later than the
   delivered head's committer time. `head_sha` is 40 hex characters,
   resolves in the repo, and is the delivered head or a descendant of it.
   If a commit lands after the bundle was made, the bundle goes stale.
4. **Trace.** `trace.zip` opens. Its `test.trace` has ≥1 `before` event
   titled `Expect "…"` whose matching `after` event has no `error`, and no
   `Expect` step whose `after` event has an `error`. `trace-actions.txt`
   contains an `Expect "` line.
5. **Polish.** The first line of `visual-qa.md` contains `PASS`, the last
   non-empty line of `visual-qa.stdout` is `PASS`, and
   `visual_qa_status == "pass"`. `"unavailable"` rejects unless the
   supervisor overrides. The claimed pass must also be backed by the run's
   own report (cas-a6a3, GH #1007). `visual-qa.json` must record
   `"status": "PASS"` and a `generatedAt` no older than the delivered commit.
   Every entry in `urls` must be local: a loopback host, `*.localhost`, a file
   URL or a bare path. The report must not record `"strict": false`. A run
   against a production or other remote origin does not count.
   `qa_record` applies the same check to an independent round that claims
   `visual_qa_status: "pass"`, counting from when the round opened.
5a. **Deployed origin (cas-a6ab, GH #1023 finding 4).** A bundle may
   declare `deployed` when local auth is impossible. gabber-studio's
   staging backend rejects a localhost origin on `/auth/session`, so an
   authenticated page had no local real-build run. The declaration needs
   all of the following:
   - a `reason` of at least 20 characters;
   - an http(s) `origin` that is not local and is listed in
     `qa.deployed_origins`, otherwise "wrong origin". An entry may be a
     per-deployment pattern with one `*` beside literal text in the leftmost
     host label, on a host of three or more labels
     (`https://<project>-*-<team>.vercel.app`). The `*` matches letters,
     digits and hyphens only, so it never crosses into another domain
     (cas-f426);
   - a `deployed_sha` that is the delivered head or a descendant of it,
     otherwise "stale";
   - a `deployment_proof` file in the bundle, fresh like every listed
     file, that names that commit, otherwise "unproven".

   The visual-QA URLs may then be on the declared origin, and nowhere else
   remote. Every listed text file and every text entry of `trace.zip` is
   scanned for credentials (session JWTs, bearer tokens, API tokens,
   cookie/authorization header values, a saved storage state). A hit is
   refused, naming the file and the kind of secret but never the value.
   An uncited bundle's refusal, and a visual-QA run against an undeclared
   remote origin, both name this route: the current `qa.deployed_origins`
   value (or that it is empty), the `cas config set qa.deployed_origins`
   command, and the `deployed` declaration (cas-f426).
6. **Critique.** `critique_score` has the five dimensions, each 0–5. It must
   meet the floor: distinctiveness, fit and hierarchy each ≥ 4, and no
   dimension at 0.
7. **Accessibility.** When `visual_change` is true, `a11y` lists the three
   files: forced-colors, reduced-motion and contrast-more.

The gate reads only the keys the manifest lists and never rejects a
bundle for extra files (contract §1).

The rejection shape matches the existing risk-proof messages:

```text
TASK CLOSE REJECTED: <task> is user-facing (<reasons>) and its QA evidence bundle is <problem>.
Produce it with: <exact command>. Then add `task action=notes id=<task> note_type=platform_proof notes="qa-bundle: <artifacts_root>/<task>/qa/bundle.json"` and retry close.
Contract: cas-qa-craft references/evidence-bundle.md.
```

Examples of the exact commands:

- Missing trace actions:
  `cd <bundle> && npx playwright trace open trace.zip && npx playwright trace actions > trace-actions.txt; npx playwright trace close`
- Visual QA:
  `node scripts/visual-qa.mjs --strict --artifact-dir <bundle>/visual-qa <url> > <bundle>/visual-qa.stdout 2>&1`
- Stale bundle: names the commit that post-dates it and says to re-run the
  worked example against `<head>`.

## 3. Skip and fixme markers

cas-d7b7 found that Playwright's healer answers a real regression with
`test.fixme()`. The run then exits 0 and stays green after the bug is
fixed. The gate therefore scans the **added** lines of the delivery diff
(`git diff -U0 <range>`), restricted to JS/TS test files: `*.spec.*`,
`*.test.*`, and files under `e2e/`, `tests/` or `test/`. It looks for:

`test.fixme(`, `test.skip(`, `test.describe.fixme(`, `test.describe.skip(`,
`test.only(`, `test.describe.only(`, `it.skip(`, `it.only(`, `describe.skip(`,
`describe.only(`, `xit(`, `xdescribe(`

A match rejects the close and lists each `file:line`, unless the matched
line or the line above it carries `cas-allow-skip: <non-empty reason>`
(for example a real `test.skip(browserName === "webkit", …)`). Allowed
markers are copied into a `✅ DECISION` note at close.

This check applies to **every** delivery, not only user-facing ones. A
healer-only delivery is test-only, so eligibility alone would never see it.

## 4. Relation to cas-619f (no double-blocking)

| | cas-0cd5 (this) | cas-619f |
| --- | --- | --- |
| Question | Did the implementer run it? | Did someone else confirm it? |
| Moment | Every close, before the merge gate | Dispatch at park, gates at merge and Cassy's post-merge completion |
| Evidence dir | `<task>/qa/` (or `<task>/journeys/<id>/`) | `<task>/independent-qa/<full-head>/<pass-id>/round-<n>/` |
| Eligibility | The shared `user_facing_reasons` | The shared `user_facing_reasons` |
| Waiver | `supervisor_override` on close, logged | `qa_waive`, logged |

- The two gates ask different questions at different moments, so they never
  reject the same missing thing twice. A failing evidence gate prevents the
  park, so no independent reviewer is spawned for a delivery the implementer
  never ran. That saves a taste-lane worker.
- On Cassy's post-merge completion, a bundle already validated at park still validates, because
  the delivered head is unchanged. The evidence gate adds no new
  requirement after the merge unless the implementer committed again.
- A `qa-pass` work item is never eligible for either gate.

## 5. Placement and code shape

- A new module, `cas-cli/src/qa_evidence.rs`, holds only the validation: the
  bundle, the ledger, the trace parser and the skip scanner. It takes paths,
  the delivered head and a git runner, so it is unit-testable with temp dirs
  and a scratch repo.
- `close_ops.rs` makes one call, `validate_qa_evidence_close(...)`,
  immediately before `run_factory_branch_merge_gate_with_attribution`, when
  `close_disposition` is Delivered and the task is not an epic or no-code.
  Standalone (non-factory) tasks take the same path; there is simply no
  park after it.
- Trace parsing uses the `zip` crate, already in `Cargo.lock` at 2.4.2
  through the updater, with the same features, so no new download is
  needed.
- **Dependency:** this builds on cas-619f's `qa_pass.rs` and `QaConfig`
  (`factory/zealous-cheetah-52`, not yet on the epic). I'll merge their
  branch into mine once their tip compiles, or rebase when the supervisor
  lands it.

## 6. Tests (proof targets: cas task close gate tests, cas verification tests)

**Unit tests** (`qa_evidence`):

- missing `bundle.json`
- valid bundle
- each file key missing or empty
- stale by mtime, by `created_at`, and by `head_sha` being an ancestor
- a failed `Expect` in the trace
- no `Expect` step at all
- critique below the floor
- `visual_qa_status: unavailable`
- `visual_change` without a11y
- a citation outside the task dir, or a symlink escape
- an `independent-qa/` citation
- skip markers: rejected, allowed with a reason, ignored in non-test files
- ledger-tier pass and fail

**MCP close tests** (`mcp_tools_test`, task close module):

- A demo_statement web task with no bundle is rejected with an actionable
  message.
- The same task with a valid bundle passes through to MERGE REQUIRED
  (park).
- A commit made after the bundle rejects as stale.
- A docs-only diff with a demo_statement is not gated.
- An added `test.fixme` rejects even on a test-only delivery.
- `supervisor_override` with a reason passes and logs a decision note.

## 7. Docs and skills

- **cas-qa-craft `SKILL.md`** (3 mirrors): a short "Close gate" pointer. The
  body lives in the cas-c3b8 reference `references/evidence-bundle.md`, so
  the 120-line cap holds.
- **cas-worker:** a "User-facing delivery" entry in
  `references/close-gate.md`. `cas-worker.md` sits at its 8,000-byte
  session-start budget, so the guidance lives in the reference.
- **cas-supervisor:** how to read the rejection and when an override is
  legitimate.

## Supervisor decisions (2026-09-23)

The supervisor approved this design (#32353) with two answers:

1. **Demo-only CLI tasks are gated, but more lightly.** They need a
   real-build PASS ledger row. When the diff changes terminal rendering,
   they also need a terminal-qa PASS receipt. They never need a Playwright
   bundle.
2. **The skip-marker check covers every delivery.** The `cas-allow-skip:`
   escape stays, and each use is logged.

The cas-c3b8 contract addendum (#32364) exempts `journey` bundles from the
polish keys. The supervisor ruled that the exemption covers only the release
journey evaluation. A journey bundle without polish proof cannot close a
delivery, so the gate keeps requiring polish.

### Integration batches

A registered supervisor can stage a parked delivery with
`task action=update id=<task> merged_into=<batch-ref>@<exact-tip-sha>`.
Cassy requires the pinned batch to contain the delivery's recorded anchor and
content, and records its base, tip and supervisor. `task show` and `epic_status`
expose the staged receipt; staged tasks stop generating worker-idle merge nags.
An empty `merged_into` clears staging. Reopening invalidates the receipt.

Ordinary close recognizes a target-reachable squash whose own first-parent
changed-path set, final blobs and modes exactly match `batch-base..batch-tip`.
The squash parent may differ from the batch base. Missing or extra paths and
changed final content fail containment. The original delivery anchor remains
its QA and executable-hook identity; batch containment supplies merge evidence
and does not waive review or evidence requirements. `commit_receipt=<squash>`
can name the integration explicitly; it does not require `supervisor_override`.

A cas-allow-skip reason satisfies the static marker check only. It does not approve missing required coverage or focused tests in CI. Follow cas-playwright-tests: required fixture/auth/data failures fail, declared optional lanes report their reasons, and the merged full report rejects unexplained skips or zero required execution. CI forbidOnly remains independent.
