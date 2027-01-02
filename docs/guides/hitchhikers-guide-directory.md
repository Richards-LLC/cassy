# Hitchhiker's Guide project directory

Cassy uses your Hitchhiker's Guide checkout for the CLI, MCP and Commander.

## Onboard the current project

From a registered Cassy checkout, run `cas guide onboard` or call the `guide`
MCP tool with `{"action":"onboard"}`. This previews the project without saving.
You can run the command yourself. An agent must be a supervisor, and over MCP a
registered one, and can onboard only its own project.

Review `entry.project`, `changed`, `missing` and the infrastructure summary in
`infra`. Fill in owners, documentation, procedures and deployment details in
`entry.project`. Use vault names only and keep credentials in 1Password. When
`missing` includes `infra`, the inventory has yet to be saved. `capabilities`
lists the available operations.

A preview never uses the project's 1Password token. Applying uses the one saved
with `cas guide token set` to check `vaults`, without changing them. With no
saved token, the vaults stay `unverified`.

In MCP, send the whole result back as `plan` with only `entry.project` edited.
Call `onboard` again to preview changes and review the updated link findings.
Use this latest result as `plan`. After approval, add `apply: true`
to **save and sync the project and its infrastructure snapshot**. For a local
save, also pass `local_only: true`. No file is needed.

The CLI accepts the same plan as a file or on standard input with `-`.

```bash
cas guide onboard > plan.json
$EDITOR plan.json
cas guide onboard plan.json > reviewed.json
cat reviewed.json
cas guide onboard reviewed.json --apply    # after approval to share
```

For local approval only, use `--apply --local-only`. Keep `evidence` and both
revisions intact. A null top-level `revision` permits creation only. If the
checkout scan, inventory or registry entry changes, start from a fresh preview
and reapply your edits.

Only `synced` confirms sharing. A `local_only` result stays on this machine.
If sync fails after saving, the CLI exits nonzero and MCP sets `isError`.
Follow `recovery`. To retry sharing after approval, pass the entire
`sync_failed` or `local_only` result back as the plan with `--apply` or
`apply: true`. It contains the saved revision. For `unsupported` or
`auth_required`, follow `recovery` and preview again before applying.

## Set up a machine once

```bash
cas guide setup ~/path/to/hitchhikers_ps
```

`CAS_GUIDE_DIR` overrides the saved checkout for one process.

## Add a local entry by project key

```bash
cas guide preview <project-key> > entry.json   # omit the key for the current project
$EDITOR entry.json                             # set scope to internal or client, check the owners
cas guide save entry.json
```

The project must already be registered on this machine (`cas known-repos list`).

## Find and edit

```bash
cas guide list --scope client
cas guide show <project-key-or-slug> > entry.json
$EDITOR entry.json
cas guide save entry.json
```

Change only `project`, and leave `revision` as it was. If someone saved the entry
after you read it, the save is refused as stale: show it again and reapply your
edit. An entry with no `cassy_project_id` needs `--project <project-key>` on its
first save. Credentials are refused, so store the vault name instead. A refused
save lists each field to fix and exits nonzero; `--json` prints the same refusal
as MCP.

Over MCP, the `guide` tool takes the same steps: `action=preview` or
`action=show`, then `action=save` with the whole returned object as `entry`.

## Run hitchhiker for your project

Supervisors keep their own project's entry and secrets current with `hitchhiker`,
and Cassy hands it that project's 1Password token:

```bash
wl-paste | cas guide token set            # reads the token from standard input; pbpaste on macOS
cas guide token status                    # present, missing or unsafe
cas guide exec -- sync pull               # any hitchhiker arguments after --
cas guide exec -- secrets vaults check <slug> --json
cas guide token clear
```

These use the current project, even before it has an entry. Add
`--project <project-key-or-slug>` for another, or `--account <service-account>`
on the `token` commands. Workers cannot run `exec`, and a supervisor can run it
only for its own project.

Tokens are private files in `~/.config/cas/op-tokens` (`CAS_OP_TOKENS_DIR`
overrides it). Only the `hitchhiker` process receives the token, so keep
`OP_SERVICE_ACCOUNT_TOKEN` out of your shell. Commands that do not use 1Password,
such as `sync`, run without a saved token.

## Use the project's secrets

`.env.op` holds `op://<vault>/<item>/<field>` pointers instead of secrets. From
the project's checkout or one of its worktrees:

```bash
cas guide env check                       # problems in .env.op, and whether op is ready
cas guide env add-pointer API_KEY op://ps-<slug>-dev/<item>/<field>
cas guide env run -- npm run dev          # secrets go only to this command
cas guide env inject                      # or write them to a new .env
```

- Pointers may use only the project's dev and prod vaults and `ps-shared-dev`.
  Any other vault, malformed line or plain secret is refused by line number,
  before `op` starts.
- `check` exits nonzero until `.env.op` is valid and Git ignores the `.env`
  beside it. `ready` means the file is valid and the saved token reads every vault it uses, so
  `op` needs no prompt. Otherwise `fix` says what to do.
- `add-pointer` uses `hitchhiker`, which also adds the env rules to `.gitignore`.
- `inject` writes `.env`, or `--to .env.<name>`. Git must ignore the file, and it
  must not exist yet. If a value has quotes, line breaks or `$`, use `run`. It
  needs a version of `op` whose `inject` has `--strict`.
- `run` removes the 1Password token from the command's environment. `op` hides
  secrets in the command's output, but not ones the command encodes or splits.

All four take `--file <path>` for another `.env.op`, relative to the checkout.
They use the token saved with `cas guide token set`, never the 1Password app.
Workers can only run `check`, which then reports `ready: false`.

## Show or change one secret yourself

A person can read or change one field in the current project's dev or prod vault.
Sign in to the 1Password CLI first, then use your own terminal:

```bash
cas guide secret reveal <item> <field> --vault dev   # shown until you press a key
cas guide secret create <item> <field> --vault dev   # new item with one hidden value
cas guide secret rotate <item> <field> --vault prod  # replaces one value, keeps the rest
```

`create` and `rotate` ask for the value without showing it. Press Ctrl-D to finish
it, then `y` to confirm the write. The project needs a saved Guide entry, and no
other vault can be named. Agents are refused, and so is a shell with
`OP_SERVICE_ACCOUNT_TOKEN`, `OP_CONNECT_HOST` or `OP_CONNECT_TOKEN` set. Rotate
Login items and items with files in the 1Password app, because the CLI could drop
their passkey or files.

If a write fails with "1Password did not confirm the write", check the item in
1Password before you try again.

## Local saves

The `save` command and MCP action edit only the local entry in `projects.yaml`.
Use `onboard` from the project checkout to review and approve sharing.

## Check for drift

```bash
cas guide show <project-key>
```

For a project registered on this machine, `show` compares the entry with the
checkout and lists differences under `drift`: changed workflows or deploy config,
environment names missing from `.env.op`, and broken or stale links. Fix the
project, or edit `project` in that output and save it. When `scan` is null,
nothing was compared, so an empty `drift` list does not mean the entry is current.
