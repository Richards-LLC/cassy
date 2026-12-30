# Hitchhiker's Guide project directory

Cassy reads and writes the `projects.yaml` in your Hitchhiker's Guide checkout.
There is no second copy: the CLI, MCP and Commander all use that file.

## Set up a machine once

```bash
cas guide setup ~/path/to/hitchhikers_ps
```

`CAS_GUIDE_DIR` overrides the saved checkout for one process.

## Add an existing Cassy project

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

## Sync

A save changes only that entry in `projects.yaml`. Cassy never commits, pulls or
pushes the Guide checkout. Pull before editing, then review, commit and push the
change there so other machines and offline Guide builds get it.

## Check for drift

```bash
cas guide show <project-key>
```

For a project registered on this machine, `show` compares the entry with the
checkout and lists differences under `drift`: changed workflows or deploy config,
environment names missing from `.env.op`, and broken or stale links. Fix the
project, or edit `project` in that output and save it. When `scan` is null,
nothing was compared, so an empty `drift` list does not mean the entry is current.
