# CI & Deploy

Set `HITCHHIKER_HUB` and pull first, as in [SKILL.md](../SKILL.md). Then validate and push.

```bash
hitchhiker registry set-ci <slug> "GitHub Actions" --workflow <file> --rollback "<steps>" --last-audited <YYYY-MM-DD>
hitchhiker registry set-deploy <slug> <platform> <environment> --method "<method>" --url <url> --notes "<notes>" --verified
hitchhiker registry remove-deploy <slug> <platform> <environment>
```

- `set-ci` replaces the CI details and keeps the deploy targets. Repeat `--workflow` for every file, and pass the rollback steps again.
- `set-deploy` replaces the target with the same platform and environment, notes included. Leave out `--verified` until you have seen that deploy work.
- Platform is `web`, `api`, `mobile_ios`, `mobile_android`, `desktop`, `worker`, `infra` or `other`.
- Write rollback steps that someone new to the project can follow.

## Detected baseline

The baseline holds the SHA-256 of each CI and deploy file. Update it after you have checked that the entry matches those files:

```bash
hitchhiker registry set-detected <slug> --json-stdin < baseline.json
```

`baseline.json` is `{"files": {".github/workflows/ci.yml": "<sha256>"}}`, with paths relative to the project's checkout. It replaces the whole baseline, so list every file. `hitchhiker registry set-detected <slug> --clear` removes it.
