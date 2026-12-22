### Fixed — Factory

- **Workers are told which tests a review waits for** — Was: the start brief and the park notice asked for one named test per changed crate, while the merge waited for every test command `scripts/ci-test-impact.py lane` prints, so a delivery could be held after hand-in. Now: both name that command and say the merge waits for it. A repository without the script keeps the old wording.
