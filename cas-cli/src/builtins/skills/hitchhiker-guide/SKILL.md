---
name: hitchhiker-guide
description: Use when updating a project's Hitchhiker's Guide entry (owner, docs, CI, deploys, procedures) or clearing its repo setup and audit gaps (.env.op, README headings, 1Password, rehearsal).
metadata:
  managed_by: cas
---

# Hitchhiker's Guide entry

Each project keeps its own entry in `projects.yaml`, in one shared Git checkout. Update yours when its owner, links, CI, deploys or recovery steps change.

## Update the entry

1. Run `hitchhiker --version`. Done when it prints 0.4.8 or later (0.4.9 for `env plan` and `env generate`).
2. Point every command at the checkout: `export HITCHHIKER_HUB="$(cat ~/.cas/guide-dir)"`. If that file is missing, ask for the checkout path and save it with `cas guide setup <checkout>`. For one command, pass `--hub <checkout>` instead.
3. Run `hitchhiker sync pull`. If it refuses because of unsaved work, leave that work alone and tell its owner.
4. Find your slug with `hitchhiker list`, then set each fact that changed. For example:

   ```bash
   hitchhiker registry set-overview <slug> "<one or two plain sentences>"
   hitchhiker registry set-doc <slug> "<title>" <url> --status verified
   ```

   `hitchhiker registry --help` lists every field, and `hitchhiker registry <command> --help` gives its arguments. Use these commands rather than editing the YAML, because an invalid edit leaves the file unchanged. Pass `verified` only for something you checked.
5. Run `hitchhiker validate`. Done when it prints `valid`.
6. Run `hitchhiker sync push --message "Update <slug>"`, then `hitchhiker sync status`. Done when it prints `Sync: synced`; until then teammates cannot see the change.

Keep secret values out of the entry. Record the vault name instead.

## Clear the Setup & Audit gaps

1. Run `hitchhiker audit <checkout> --slug <slug>`. It is read-only and lists a missing `.env.op`, unmapped keys and missing README headings.
2. Write the missing README sections: prerequisites, environment setup, startup, tests, architecture, release and rollback, and communication rules. The audit finds headings only, so check that the text is true.
3. Create `.env.op`, which holds pointers to secrets and no values:

   ```bash
   cas guide exec -- env plan --slug <slug> --checkout <checkout> --env-op <path> --json
   cas guide exec -- env generate --slug <slug> --checkout <checkout> --env-op <path> --yes
   hitchhiker env validate <checkout>/<path>
   ```

   `<path>` is relative to the checkout. If the plan lists keys that need a dev seed, add `--approve-dev-seed --item <new item>` to `generate`, or save a whole env file with `cas guide exec -- secrets seed <slug> --from <env file> --item <new item> --write-env-op <checkout>/<path> --yes`. Both write to 1Password.
4. Preview with `cas guide exec -- setup <slug> --workspace <parent folder> --dry-run`, then repeat it without `--dry-run`. This writes the project's local `.env`.
5. After someone follows the README without coaching, log the drill:

   ```bash
   hitchhiker rehearsal record <slug> --workflow "<name>" --tester "<name>" --date <YYYY-MM-DD> --commit-sha <sha> --evidence <url> --passed
   ```

   Leave out `--passed` and add `--first-gap "<what was missing>"` if they got stuck. Then validate and push as above.

Done when the audit reports no gap you can fix.

## 1Password

`secrets`, `project`, `setup`, `env plan` and `env generate` can contact 1Password, so a supervisor runs them as `cas guide exec -- <args>`. That gives the project's saved token to that one process. `sync`, `registry`, `validate`, `audit`, `infra`, `rehearsal` and the other `env` commands need no token.

`cas guide token status` says whether a token is saved. If it is `missing`, ask the operator to pipe it to `cas guide token set` in their own terminal. Never accept a token pasted into chat, and never run bare `op`: it opens prompts on the operator's screen.
