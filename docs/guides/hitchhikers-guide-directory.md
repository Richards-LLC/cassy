# Hitchhiker's Guide project directory

Cassy uses your Hitchhiker's Guide checkout for the CLI, MCP and Commander.

## Onboard the current project

From a registered Cassy checkout, run `cas guide onboard` or call the `guide`
MCP tool with `{"action":"onboard"}`. This previews the project without saving.
`capabilities` lists available operations. Review `entry.project`, `changed`,
`missing` and the vault status. Fill in
owners, documentation, procedures and deployment details in `entry.project`.
Use vault names only. Keep credentials in 1Password. Review the infrastructure
summary in `infra`. When `missing` includes `infra`, the inventory has yet
to be saved.

In MCP, send the whole result back as `plan` with only `entry.project` edited.
Call `onboard` again to preview changes and review the updated link findings.
Use this latest result as `plan`. After approval, add `apply: true`
to **save and sync the project and its infrastructure snapshot**. For a local save, also pass
`local_only: true`. No file is needed.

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
