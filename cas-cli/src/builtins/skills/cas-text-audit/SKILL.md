---
name: cas-text-audit
description: Use when auditing agent docs (AGENTS.md, skills, rules, specs) for prose vs rules and lints, or for which instructions earn their context; not for writing docs (cas-writing-for-agents) or auditing tests (cas-test-audit).
metadata:
  managed_by: cas
---

# Agent-facing text audit

Text an agent loads costs context every session, and prose a check could enforce drifts from the code. Replace what a check can hold, then measure whether the remaining text helps. Write or reshape a document with [cas-writing-for-agents](../cas-writing-for-agents/SKILL.md); audit tests, including tests that pin wording, with [cas-test-audit](../cas-test-audit/SKILL.md).

The scripts below are Cassy's reference implementations under `scripts/`. In another project, build the same contract with its own tooling.

## 1. Inventory

1. List every agent-facing file: instruction files, rules, skills, hook-injected text, architecture and spec docs. One row per claim with columns `path,bytes,delivery,claim_id,claim_excerpt,class,evidence,proposed_mechanism`. `delivery` is `always_loaded`, `session_start_injected`, `on_demand_skill`, `linked_from_instructions` or `never_linked`.
2. Classify each claim. RESTATES: code or types already say it; delete. ENFORCEABLE: a lint, compiler check, typed API or test can say it; build the check, then delete the prose. JUDGMENT: no check can say it; keep only if concise. Cite the code line that restates or enforces it in `evidence`. Read-only spikes, one per directory, run in parallel.
3. Count 30-day opens per file from Claude Code and Codex transcripts: a Read call, a shell read or a skill load. Text that only sat in the system prompt, an auto-loaded file or hook output is not an open. A never-opened file is a delete candidate, not yet a deletion.

Done when every file has a row, every claim has a class and a cite, and a summary gives bytes per class and the top files by RESTATES plus ENFORCEABLE.

## 2. Enforce, then prune

1. Group ENFORCEABLE claims by the check that would hold them and open one task per mechanism, so a class of drift dies once. Land the check before deleting its prose, so no rule is ever unguarded.
2. Give each check a negative control: a fixture it must reject. A check that cannot fail is prose in code.
3. Reuse the reference checks: `python3 scripts/check-doc-identifiers.py` fails when a path, `cas` command, tool action, config key or gate code that a doc names no longer exists (scope and reasoned `allow` entries live in `scripts/doc-identifiers.json`; controls in `scripts/test-check-doc-identifiers.py`); `python3 scripts/check-removed-terms.py` fails when a scoped doc names a retired feature (controls in `scripts/test-check-removed-terms.py`).
4. Test behavior; a test that pins a doc sentence fails on a rephrase and guards nothing.
5. Delete the RESTATES prose and cut root instructions to the JUDGMENT lines no check can catch.

Done when every deleted claim names the check or code line that now holds it and each new check rejects its negative control.

## 3. Blinded ablation

Measure the text that remains before keeping it. Fix the prune rule below before the first run; it is the default, and the operator approves any change.

1. Pick one or two real tasks: fixed bugs from the project's history, as a directory `scripts/text_ablation/tasks/<id>/` holding `task.json` (`base_sha`, `fix_sha`, `check_cmd`, probes), `prompt.txt`, `rubric.json` and `probes/`. Probes are the original regression test, existing-behavior tests and stress cases. Confirm each regression and stress probe fails on the base and passes with the fix.
2. Set what each condition deletes in `scripts/text_ablation/conditions.json`. A is the full current text, B is domain-only instructions, C is the minimal root instructions with no skills and no extra docs. Conditions differ only in text.
3. Isolation needs a Mac (the harness sandboxes replicates with Seatbelt). Run `python3 scripts/text-ablation.py preflight --out <scratch>` for every scratch directory you use, all outside the repository, then `python3 scripts/text-ablation.py freeze --task <id>` once; it hashes the prompt, rubric and probes, and a later edit refuses to run.
4. Screen for sensitivity in a spare scratch directory: `python3 scripts/text-ablation.py once --task <id> --out <spare> --cond A --rep 1 --worker-model <worker> --judge-model <judge>`, then the same with `--cond C`. When both score 9 or higher, the task never exercises the text; swap it for a harder one.
5. Run `python3 scripts/text-ablation.py matrix --task <id> --out <scratch> --worker-model <worker> --judge-model <judge>`. Each replicate is a fresh clone with a fresh agent home; a separate judge model grades the diff and build output with branch names, SHAs and notes stripped, and probe tests run beside it. Read `leak.json` in every replicate: which text files the agent opened versus what only sat in its prompt. Discard and rerun a replicate that opened agent-facing text its condition removed.
6. Run `python3 scripts/text-ablation.py compare --task <id> --out <scratch>` for the medians and each pair's decision.

> Pre-registered prune rule (fixed before any eval run; changes need the operator): each run scores 0-10 = rubric (judge, blinded) weighted 50% + probe tests passed weighted 50%. Compare medians of 3 replicates. Text in A but not B is kept only if median(A) >= median(B) + 2. Text in B but not C is kept only if median(B) >= median(C) + 2. A condition with any replicate failing a stress test that the smaller condition passes loses that tie. Ties and inconclusive results resolve to the smaller text set. Judge model differs from the worker model.

Done when `compare` reports three scored replicates per condition and every `leak.json` has been read.

## 4. Scorecard

1. Publish one scorecard: per-replicate scores, medians and stress failures by task and condition; the leak result; one verdict per pair from `compare`; the never-opened files from step 1; where extra text hurt (a larger condition scored lower or failed a stress probe) and where it helped.
2. Delete the paths the rule drops. A keep verdict on any task protects that path everywhere, including installed copies of a skill. Stage the delete list by directory, never-opened files first.
3. When every median is 9 or higher, or the conditions tie, the tasks did not exercise the text and the rule drops all of it by default. Hold the deletes, tell the operator, add a task that exercises the process text and rerun before deleting.
4. Turn each failure that recurs across replicates into a test or lint through step 2, never new prose.

Done when the scorecard holds a verdict for every pair and the delete list is staged or the hold is reported to the operator.
