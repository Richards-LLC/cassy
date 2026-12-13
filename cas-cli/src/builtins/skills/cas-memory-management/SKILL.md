---
name: cas-memory-management
description: Use when facts, preferences, learnings, decisions, or context should persist beyond the current session.
metadata:
  managed_by: cas
---

# Cassy Memory Management

Cassy stores durable memory entries in its SQLite-backed entry store. Use the
`memory` tool for entry lifecycle operations, and use
`search` when you need to find a memory by topic. Store useful
project facts proactively, especially after a non-trivial diagnosis or design
decision.

## Valid Actions

**Valid `memory` actions** (exact list — do not invent others): `remember`, `get`, `list`, `update`, `replace`, `history`, `as_of`, `delete`, `archive`, `unarchive`, `helpful`, `harmful`, `mark_reviewed`, `recent`, `set_tier`, `opinion_reinforce`, `opinion_weaken`, `opinion_contradict`.

## Request Fields

These are the fields on the unified `MemoryRequest`. `action` is required;
the other fields are optional and apply to the actions described here.

- `action`: operation name from the valid-actions list above.
- `id`: entry ID for `get`, `update`, `replace`, `history`, `as_of`, `delete`, `archive`, `unarchive`,
  `helpful`, `harmful`, `mark_reviewed`, `set_tier`, `opinion_*`, `replace`,
  `history`, and `as_of`.
- `content`: text for `remember`, `update`, and `replace`. Also used as evidence
  for `opinion_*` actions.
- `entry_type`: one of `learning`, `preference`, `context`, `observation`, or
  `handoff` for `remember` (default: `learning`); any other value is rejected
  and nothing is stored. A `handoff` is the note for the next session: saving
  one supersedes your role's previous handoff (kept as history, never
  overwritten), skips the overlap check, and session start shows only the newest;
  shape it as the Handoff Brief in
  [body-templates.md](references/body-templates.md#handoff-brief).
- `tags`: comma-separated tags for `remember`; for `list`, every supplied tag
  must match case-insensitively.
- `title`: optional entry title for `remember`, `update`, and `replace`.
- `importance`: `0.0` through `1.0` for `remember` (default: `0.5`).
- `tier`: `working`, `cold`, or `archive` for `set_tier` and `list`.
- `limit`: maximum results for `list`, `recent`, and `history`. The history
  default is 10 with a cap of 100.
- `scope`: `global` or `project` for `remember` (default `project`).
  `list` also accepts `all`. Versioned decisions use `project`.
- `team_id`: team filter for `list` or explicit team association for
  `remember`. On versioned actions, selects the protected team scope.
- `bypass_overlap`: `true` skips the overlap check (bulk imports and tests only).
- `mode`: `interactive` (default) or `autofix` for `remember`.
- `expected_updated_at`: RFC3339 timestamp for a `remember` autofix merge. A
  stale value returns a non-mutating conflict.
- `sort`: `created`, `updated`, `importance`, or `title` for `list`.
- `sort_order`: `asc` or `desc` for `list` (default: `desc`).
- `valid_from`: optional RFC3339 start timestamp for `remember` and `replace`.
- `valid_until`: RFC3339 expiry timestamp for `remember` and `replace`. Required on `remember` for a
  stakeholder constraint tagged `stakeholder:<name>,constraint` or
  `stakeholder-constraint:<name>`; ordinary memories may omit it.
- Supersession: update the old note's tags to include
  `superseded,superseded-by:<replacement-id>`, retaining its other tags. This
  expires it and removes it from session context, including pinned context;
  explicit retrieval still returns its historical words. Never broaden an
  earlier stakeholder instruction into a standing rule. Attributed rules store
  `stakeholder`, `stakeholder_quote` (verbatim), `stakeholder_scope`, and a
  `review_after` for a hard rule.
- `personal`: set `true` on `remember` to skip team auto-promotion. An
  explicit `team_id` takes precedence.
- `expected_revision`: decimal revision string required by `replace`. Use
  `"0"` to record a new decision.
- `client_mutation_id`: unique ID for a `replace` intent. Reuse the same ID
  and payload after an interrupted request.
- `change_reason`: optional reason for the decision or its replacement.
- `source_ids`: optional array of evidence IDs permitted in the scope.
- `as_of`: RFC3339 instant required by the `as_of` action.
- `author_id`: optional author for reads in an authorized team scope.
  Reads default to the signed-in account.

## Versioned Decisions

On a project scope already protected by Cloud, call `replace` with a new
stable `id`, `expected_revision="0"`, a unique `client_mutation_id`, and the
decision in `content`. Omit `team_id` for the signed-in account's personal
Cloud scope, or supply it for a protected team. A later `replace` takes the
previous revision and a new mutation ID. Supply the full content and any title,
tags, importance, or evidence you want retained on the new revision.
A stale write returns `revision_conflict` with the current revision. Review
`history` before deciding whether to submit another replacement.

`history` returns newest revisions first. `as_of` returns the revision
effective at the supplied instant or null. Each result includes the recorded
date, validity dates, effective end, change reason, and permitted evidence IDs.
An empty evidence list reports `source_status="unknown"`. The effective
start is inclusive and the effective end is exclusive. Deleted decisions
return empty history and no as-of revision. The ordinary memory lifecycle
continues to use the existing unversioned entry store.

## Lessons That Must Stick

A lesson about an operation is tagged `operation:<op>` (`release-cut`,
`spawn`, `report` or `epic-close`). Starting that operation surfaces
every tagged lesson as a short checklist, so the tag, not wording, decides
recall. Prefer removing the cause: a default or auto-fix, then a seconds-long
preflight, then a gate row; a memory is the last rung. Name the rung the
lesson reached in its body. A lesson that recurs after two entries needs a
P0/P1 task that removes the cause.

## Content and Frontmatter

The `content` field is the authoritative memory body. It may begin with a YAML
frontmatter block followed by Markdown prose. Frontmatter is embedded in the
entry content; it is not a separate document or filesystem record. Frontmatter
fields: [schema.yaml](references/schema.yaml) and
[body-templates.md](references/body-templates.md); overlap scoring and
response examples: [overlap-detection.md](references/overlap-detection.md) and
[response-shapes.md](references/response-shapes.md).

## Choosing Memory vs Other Records

Use a memory for an enduring fact, preference, lesson, or local constraint;
tasks, knowledge pages, and specs cover the rest. The decision table and the
`update` / `archive` / `unarchive` / validity-window lifecycle live in
[lifecycle-and-storage.md](references/lifecycle-and-storage.md).

To review the memories already stored for outdated, duplicate or ephemeral
entries, use [cas-memory-audit](../cas-memory-audit/SKILL.md).
