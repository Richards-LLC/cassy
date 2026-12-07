---
name: cas-test-audit
description: Use when auditing test value, flake history, dead/duplicate coverage or wording pins, or running an approved deletion campaign; not for writing one new test or auditing agent docs (cas-text-audit).
metadata:
  managed_by: cas
---

# Test value audit

Default: one read-only pass inventories test value, nondeterminism and the project's failure history. It changes no audited test and never runs the full local suite.

1. **Scope.** Name the project, source revision, runners and task artifact directory. Read its DESIGN.md before producing a human-facing report.
2. **Complete the bounded history evidence.** Cover about thirty days: CI attempts/reruns, same-SHA or same-tree flips, queue ejections and green requeues, flaky/quarantine issues, skip lists and Cassy notes. The script reads at most five hundred CI runs and one hundred issues per query; report truncation, unavailable sources and the dates actually covered. Read-only fan-out may review separate buckets. Search Cassy for this project's flake/queue incidents and read relevant notes; inspect current runner skip/exclusion configuration. Inspect native receipts for named failures and executed passes on identical source. Feed those observations into the **same invocation** with `--history-evidence <json>`; its shape is `{ "findings": [...], "coverage": {...} }`, with the same finding fields as `audit.json`. Keep original receipts, run/issue URLs and note citations beside the report. Historical findings stay in the report even when source was subsequently fixed/deleted.
3. **Calibrate.** Hand-check up to ten rows per detector, recording held/sample and false positives. Under fifty percent means `noisy, not proposed`. Low-confidence rows remain inventory, never deletion proposals. A gate needs ninety percent precision and explicit operator approval; this audit is never a gate.
4. **Classify and measure.** Review dead/disabled, superseded, duplicate, restated implementation, style/wording pins, slow and flake-prone tests together. Quote both assertion paths for duplicates; cite the retiring commit for superseded tests. Prove dead code with runner inventory/compiler/caller evidence, not test-only references. Follow [ci-timing](references/ci-timing.md) when making a cost claim; otherwise say cost and flake rate are unmeasured. Keep build time separate from test time. Measure flake rate with [cas-playwright-debug](../cas-playwright-debug/SKILL.md#measure-a-flake); CI retry outcomes alone are not a diagnosis. Compare spec titles with their final independent assertions using [cas-playwright-tests](../cas-playwright-tests/SKILL.md), flagging missing outcomes, sabotage evidence or required coverage.
5. **Deliver and stop.** Publish the report, raw JSON and historical evidence as artifacts, with counts per class, precision, unmeasured inputs and decisions from [ledger](references/ledger.md). Link flake-prone findings to the assigned fix-or-delete batch. No cuts during the audit: a separate approved batch names surviving coverage or `none needed: dead/superseded` and measures any promised saving.

## Approved deletion campaign

1. Slice by subsystem. Triage the measured inventory: fixed sleeps → wording/prose pins → no assertions → disabled → duplicates.
2. Read production code first. Keep the strongest owner per contract; delete redundant tests, never the only regression guard.
3. Record a per-area ledger: removed tests, remaining contracts/owners, risks. Prove the surviving coverage and merge each slice separately.
