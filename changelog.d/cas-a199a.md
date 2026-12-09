### Fixed — Releases

- **Release cut refuses an unbuilt main up front** — Was: `scripts/release.sh` cut from a main that no main-push Fast Validation run had built, spent a batch browser walk and opened the PR, and only then did the PR's admission step refuse it (v4.87.0, about 30 minutes lost). Now: the cut asks the same admission check (`scripts/check-release-pr-admission.sh`) about its base before it prepares anything and refuses with the base and the latest commit that did build; `--dry-run` still prepares locally.
