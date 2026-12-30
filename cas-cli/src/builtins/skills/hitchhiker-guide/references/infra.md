# Infra

Set `HITCHHIKER_HUB` and pull first, as in [SKILL.md](../SKILL.md). `infra` needs no token, never changes the checkout and never opens `.env` files.

1. Run `hitchhiker infra <checkout> --save --slug <slug>`. It saves `guide/infra/<slug>.json` in the hub and ends with the readiness score and the open actions. Add `--json` for the full report. Without `--save`, the backup owner and rehearsal always count as missing.
2. Clear what it lists:

   | Gap | Points | Fix |
   | --- | --- | --- |
   | Setup gap marked critical, such as no `.env.op` | 30 | [setup-and-audit.md](setup-and-audit.md) |
   | Vendor missing a key | 20 | Map it in `.env.op`, see below |
   | No backup owner | 20 | `hitchhiker registry set-backup <slug> "<name>"`, with a person the operator named |
   | No verified rehearsal | 20 | `hitchhiker rehearsal record`, step 5 of [setup-and-audit.md](setup-and-audit.md) |
   | Medium actions: unmapped keys, README headings, unverified deploys | 10 | Fix each; mark a deploy you checked with [ci-and-deploy.md](ci-and-deploy.md) |

3. Save again with step 1, then run `hitchhiker validate` and `hitchhiker sync push --message "Update <slug> infra"`.

Done when the only open actions left need someone else, and you have told them.

## Vendor keys

Vendors come from the checkout's lockfiles, and a vendor counts as covered when `.env.op` has a key with its prefix, such as `SENTRY_`. Map missing keys as in step 3 of [setup-and-audit.md](setup-and-audit.md).

If the project does not use the vendor, remove the package rather than adding a fake key.

## Duplicate or stale lockfiles

The report's `Read` line names every lockfile. A leftover `package-lock.json`, `yarn.lock` or `pnpm-lock.yaml` adds duplicate rows and vendors the project no longer uses. Keep the one that the `packageManager` field and CI use, and delete the others in the project's repository.

## GitHub Actions

The report lists each workflow and the names of the secrets it reads, never values. Compare them with `gh secret list --repo <owner>/<repo>`, and tell the operator which are missing. Keep the CI entry current with [ci-and-deploy.md](ci-and-deploy.md).

## Compare projects

`hitchhiker infra radar` compares vendors and versions across every saved snapshot.
