### Fixed — Factory

- **Harness auto-updates no longer take Grok offline** — Was: Cassy trusted exactly Grok 1.0.40, so the host's auto-update to a newer Grok marked Grok `Unavailable` on every probe and routing skipped it. Now: a Grok at or above the validated 1.0.40 stays `Available` and `cas factory preflight` shows it as version drift (validated versus live); only an older Grok, a missing binary or a failed login is `Unavailable`. Codex's feature probe likewise reads any Codex at or above the reviewed 0.163.0 instead of only that exact build.
