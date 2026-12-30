---
name: hitchhiker-guide
description: Use when updating a project's Hitchhiker's Guide entry (owner, docs, CI, deploys, procedures), clearing its setup and audit gaps, or maintaining its infra and brand kit records.
metadata:
  managed_by: cas
---

# Hitchhiker's Guide entry

Each project keeps its own entry in `projects.yaml`, in one shared Git checkout. Update yours when its owner, links, CI, deploys or recovery steps change.

## Update the entry

1. Run `hitchhiker --version`. Done when it prints 0.4.8 or later (0.4.9 for `env plan` and `env generate`).
2. Point every command at the checkout: `export HITCHHIKER_HUB="$(cat ~/.cas/guide-dir)"`. If that file is missing, ask for the checkout path and save it with `cas guide setup <checkout>`. For one command, pass `--hub <checkout>` instead.
3. Run `hitchhiker sync pull`. If it refuses because of unsaved work, leave that work alone and tell its owner.
4. Find your slug with `hitchhiker list`, then make the change with the page for its tab:

   | Guide tab | Read |
   | --- | --- |
   | Overview & Strings | [overview-and-strings.md](references/overview-and-strings.md) |
   | CI & Deploy | [ci-and-deploy.md](references/ci-and-deploy.md) |
   | Setup & Audit | [setup-and-audit.md](references/setup-and-audit.md) |
   | Procedures & Docs | [procedures-and-docs.md](references/procedures-and-docs.md) |
   | Infra | [infra.md](references/infra.md) |
   | Brand kit | [brand-kit.md](references/brand-kit.md) |

   Use the commands rather than editing the YAML, because an invalid edit leaves the file unchanged. `hitchhiker registry <command> --help` gives every option. Mark something verified only after you checked it.
5. Run `hitchhiker validate`. Done when it prints `valid`.
6. Run `hitchhiker sync push --message "Update <slug>"`, then `hitchhiker sync status`. Done when it prints `Sync: synced`; until then teammates cannot see the change.

Keep secret values out of the entry. Record the vault name instead.

## 1Password

`secrets`, `project`, `setup`, `env plan` and `env generate` can contact 1Password, so a supervisor runs them as `cas guide exec -- <args>`. That gives the project's saved token to that one process. `sync`, `registry`, `validate`, `audit`, `infra`, `rehearsal`, `brand-guide` and the other `env` commands need no token.

`cas guide token status` says whether a token is saved. If it is `missing`, ask the operator to pipe it to `cas guide token set` in their own terminal. Never accept a token pasted into chat, and never run bare `op`: it opens prompts on the operator's screen.
