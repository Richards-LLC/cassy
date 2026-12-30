# Overview & Strings

Set `HITCHHIKER_HUB` and pull first, as in [SKILL.md](../SKILL.md). Then validate and push.

```bash
hitchhiker registry set-overview <slug> "<what it is, in one or two sentences>"
hitchhiker registry set-owner <slug> "<name>"
hitchhiker registry set-backup <slug> "<name>"
hitchhiker registry set-scope <slug> internal
hitchhiker registry classify <slug> assigned --reason "<why>"
hitchhiker registry set-repo <slug> <owner>/<repo>
hitchhiker registry set-slack <slug> "#<channel>"
hitchhiker registry set-cassy-id <slug> <cassy-project-id>
hitchhiker registry set-string <slug> <key> "<value>" --label "<label>" --kind url
hitchhiker registry remove-string <slug> <key>
```

- Owners are people the operator named. Leave `TBD` rather than guess.
- Scope is `internal` or `client`.
- Classification is `assigned`, `candidate`, `shared_dependency`, `out_of_scope` or `legacy`.
- A string is a copyable value that is not secret. Its kind is `url`, `repo`, `identifier` or `note`, and setting the same key replaces it.
- `set-overview`, `set-repo`, `set-slack` and `set-cassy-id` take `--clear` in place of the value.

## Vault records

`cas guide exec -- secrets vaults create` and `share` record vault IDs for you. Record them by hand only to repair an entry:

```bash
hitchhiker registry set-vault-ids <slug> --dev-id <id> --prod-id <id>
```

`hitchhiker registry set-vault-groups --dev-group "<group>" --prod-group "<group>"` changes who every project's vaults are shared with, so run it only when the operator asks.
