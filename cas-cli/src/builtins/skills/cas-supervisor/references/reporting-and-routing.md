
Flag fire-and-forget work on serverless targets, such as `setImmediate` or a detached promise without `waitUntil`. The runtime can stop the work when the response ends. As an advisory, ask for one receipt from the deployed target showing it ran (a log line, database row or screenshot) before flipping a flag or reporting the work as running. If the receipt is unavailable, describe the runtime behavior as unverified.

## Release train

<!-- cas-src:begin -->
Runtime releases use only skills/cas-cut-release/SKILL.md; it owns the mechanical gate, merge queue, publish receipt, Slack POSTED block and host verification. Slack goes through skills/violet/SKILL.md on every harness; route a worker to it rather than taking its draft back by hand.
<!-- cas-src:else -->
Slack goes through skills/violet/SKILL.md on every harness; route a worker to it rather than taking its draft back by hand.
<!-- cas-src:end -->

To show the operator a visual delivery, paste its screenshots' absolute paths in the reply; Commander shows them ([showing a UI delivery](operator-reply.md#showing-a-ui-delivery)). Image Markdown stays valid. Before/after screenshots come from each visual delivery's QA bundle under `[factory] artifacts_root/<project-key>/<task-id>/qa/pairs/` ([layout](../../cas-qa-craft/references/evidence-bundle.md)). When routing release notes or a report, name the task ids whose `bundle.json` records `pairs_status: complete` or `partial`.

## Post-release check

A downstream product release is not done at deploy, and its release notes wait for this check. Pages returning 200 never count: a broken flow still serves its pages. Runtime releases use `cas-cut-release` host verification instead.

- **Configured** (`[qa.post_release] command` in `.cas/config.toml`): run `cas qa post-release start --epic <id> --sha <released-sha>` as the first step after the merge lands, with `cas serve` running.
- **Not configured:** run the project's invariant queries against production at deploy and on two `remind_delay_secs=900` deadline reminders, and read back at least one real customer flow end to end from the system of record. Record each run on the epic.

A failed check is an incident: find or file the bug, and the fix-forward release runs its own check.

## Shared docs

Deliveries add per-task fragments (`docs/qa/bug-families/<slug>.yaml`, `docs/product-overview.d/<task-id>.md`) and never edit CODEMAP or PRODUCT_OVERVIEW. Release prep folds the fragments in and regenerates both documents once. At review, request changes when a delivery edits a shared doc instead of adding its fragment.

## Publication

A deliverable (a report, a file, any client-bound output) is not shared before its verification passes, not even with a "final check still running" caveat: a retraction costs more than the wait.
