### Fixed — Releases

- **Release retry keeps the notes draft** — Was: a failed PR handoff had already deleted the untracked `--notes` draft, so rerunning the same command died with "--notes file not found". Now: the draft is settled only after the PR handoff succeeds, so the same command reruns.
