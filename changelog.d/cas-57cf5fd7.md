### Removed — Continuous integration

- **CI orchestration scripts are gone** — Was: `scripts/` carried the CI tiers, diff classifiers, assembly proof, sharding, queue-flake and receipt tooling, and `release-gate.sh`. Now: only the source tests, the build and test runners, and the release tooling remain; `ci-test-impact.py lane` still names the tests a delivery runs.
