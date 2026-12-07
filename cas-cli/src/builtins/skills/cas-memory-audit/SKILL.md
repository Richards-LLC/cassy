---
name: cas-memory-audit
description: Use when asked to audit memories, find outdated memories or clean up memory, with dry-run verdicts and evidence, then one reversible archive pass; not for saving one memory (cas-memory-management) or auditing docs (cas-text-audit).
metadata:
  managed_by: cas
---

# Memory audit

A false memory misleads every later session that loads it. This audit judges each memory against current evidence, reports a dry run, and archives only what the operator approves. `archive` hides an entry and `unarchive` restores it, so nothing is lost. Writing, editing and superseding single memories belongs to [cas-memory-management](../cas-memory-management/SKILL.md); auditing docs, rules and skills belongs to [cas-text-audit](../cas-text-audit/SKILL.md).

## 1. Inventory

1. Work from the project's main checkout: inside a worktree, `memory action=list` hides entries scoped to other branches.
2. Run `memory action=list limit=1 scope=project` and read the total from its header, then `memory action=list limit=<total> scope=project sort=created sort_order=asc`. Global entries stay out: other projects read them. The list shows active entries with a short preview; archived ones are absent.
3. Open a ledger file outside the repository with one row per entry: `id,class,evidence`. Write verdicts as you go, fifty entries at a time, so a recycled session resumes from it.

Done when the ledger has a row for every listed ID.

## 2. Classify

Read an entry's full text with `memory action=get id=<id>` when its preview cannot settle the verdict. `get` reinforces the entry and, while `memory.decay.promote_on_access` is on, lifts a cold or archive-tier entry back to working; it changes no content, tag or archive state.

Give each entry one class and write its evidence in the ledger:

| Class | Meaning | Evidence |
| --- | --- | --- |
| Keep | still true and useful | none |
| Outdated | a claim that is now false | the file, version or command output that shows it false, such as "uses Next.js 15" against `package.json` showing next 16.4 |
| Ephemeral | shutdown, handoff or finish note for work that is done | the closed task or merged branch it names |
| Off-project | about another project | the other project's repo, path or service it names |
| Duplicate | repeats another memory or an instruction-file line | the surviving memory ID, or the AGENTS.md or CLAUDE.md line |
| Unsure | depends on current Cassy behavior or state you did not check | what would settle it |

Check an Outdated claim by reading the file or running the command now. A claim you cannot check is Unsure: a wrong archive hides a true fact, a wrong keep costs one line.

Two findings leave the classes and go to the operator as their own decisions:

- Secrets: any entry holding a plaintext credential (API key, token, password, private key). Record its ID and credential kind, never the value, and never call a service with the credential: a test call can trip alerts or lock the account.
- Conflicts: an entry that contradicts AGENTS.md or CLAUDE.md. Record both claims side by side; the operator picks the winner.

Done when every ledger row has a class and every row except Keep has its evidence.

## 3. Dry run

Report in this order, then stop and ask which classes to archive, recommending Outdated, Ephemeral and Duplicate:

1. Secrets: IDs and kinds. The operator moves each value to their secret store and rotates it; archiving leaves the value in the store, so rotation is the fix. After they confirm, `memory action=update id=<id> content=<text with a reference in place of the value>`.
2. Conflicts: both claims per pair.
3. A table of class, count and what approval does (Keep and Unsure: nothing).
4. ID lists per class. Outdated rows read `id | false claim | evidence`; Duplicate rows add the survivor; Unsure rows add what would settle them.

Nothing is archived or updated before the operator answers. Done when the operator holds the report and the question.

## 4. Archive pass and undo

1. Write the approved ID list to the ledger under `archived <date>`; it is the undo list.
2. Run `memory action=archive id=<id>` for each ID. An archived entry drops out of `list`.
3. Run `memory action=list limit=1 scope=project` again and report the total beside the number archived; it falls by exactly that many.
4. Tell the operator the undo: `memory action=unarchive id=<id>` per ledger ID restores the entry and its search index, and `memory action=get id=<id>` still reads it (`Archived: true`). `list tier=archive` is the decay tier of entries still listed, not the archived set.

An Outdated entry the operator wants corrected instead, such as the new Next.js version in an otherwise useful memory: copy its old text into the ledger, then `memory action=update id=<id> content=<corrected text>`; the copy restores it.
