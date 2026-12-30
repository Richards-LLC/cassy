# Setup & Audit

Set `HITCHHIKER_HUB` and pull first, as in [SKILL.md](../SKILL.md). `<checkout>` is the project's own checkout.

1. Run `hitchhiker audit <checkout> --slug <slug>`. It is read-only and needs no token. It lists a missing `.env.op`, unmapped keys and missing README headings.
2. Add the README sections it names. It looks for eight: prerequisites, environment setup, startup, health check, tests, architecture, release and rollback, and communication rules. It finds headings only, so run each command you document.
3. Create `.env.op`, which holds pointers to secrets and no secret values. `<path>` is relative to the checkout. Declare it once with `hitchhiker registry set-env-files <slug> --file <path>`, repeating `--file` for each one, because this replaces the list.

   ```bash
   cas guide exec -- env plan --slug <slug> --checkout <checkout> --env-op <path> --json
   cas guide exec -- env generate --slug <slug> --checkout <checkout> --env-op <path> --yes
   hitchhiker env validate <checkout>/<path>
   ```

   If the plan lists keys that need a dev seed, they are not in 1Password yet. Use one of these; both write to the dev vault, and the item name must be new:
   - Add `--approve-dev-seed --item <new item>` to `env generate`.
   - Save a whole env file: `cas guide exec -- secrets seed <slug> --from <env file> --item <new item> --write-env-op <checkout>/<path> --yes`. Replace `--yes` with `--dry-run` to see the key names first.

   For one secret, run `cas guide exec -- secrets add <slug> --vault dev --item <new item> --key <KEY> --value-stdin --write-env-op <checkout>/<path> --yes < <file>`. For one already in 1Password, run `hitchhiker env add-pointer <checkout>/<path> <KEY> "op://<vault>/<item>/<field>"`.

   If the vaults are missing or not shared, `cas guide exec -- secrets vaults check <slug>` says so. `create` or `share` in place of `check`, with `--yes`, fixes it.
4. Preview local setup, then run it. The second command clones the project if it is missing and writes its `.env`; the third lists any key still missing. `<folder>` holds your checkouts.

   ```bash
   cas guide exec -- setup <slug> --workspace <folder> --dry-run
   cas guide exec -- setup <slug> --workspace <folder>
   hitchhiker env check <checkout>/<path> <checkout>/.env
   ```

5. Have someone follow the README without coaching, then log the drill:

   ```bash
   hitchhiker rehearsal record <slug> --workflow "<name>" --tester "<name>" --date <YYYY-MM-DD> --commit-sha <sha> --evidence <url> --passed
   ```

   If they got stuck, replace `--passed` with `--first-gap "<what was missing>"`. Only a pass with evidence and no gap marks the project verified, so never log one that did not happen.
6. Run the audit again, then `hitchhiker validate` and `hitchhiker sync push --message "Update <slug>"`. Commit the README and `.env.op` in the project's own repository.

Done when the audit lists no gap you can fix.
