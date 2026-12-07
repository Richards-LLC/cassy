### Fixed — Releases

- **A release cut takes only files admission accepts** — Was: `scripts/release.sh` carried an earlier version's untracked `docs/release-reports` files into the release commit, release admission refused the PR, and the cut had already removed them from the invoking checkout. Now: one rule, `scripts/release-files.sh`, decides what a release for a version may contain; the cut and admission both use it, files it leaves out stay in place, and the cut names them in one line before it commits.
