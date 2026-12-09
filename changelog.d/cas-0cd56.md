### Fixed — Factory

- **Agent `gh` reads stop spending the shared GitHub quota** — Was: agent shells looping `gh run list`, `gh run view`, `gh run watch` and `gh api` went straight to GitHub, about 1,570 of the 5,000 hourly calls in the Dec 8 exhaustion. Now: the `gh` an agent's shell finds first answers those reads from the shared conditional cache, so an unchanged poll is a free 304 and runs the real `gh` only on a change. Writes, other commands and terminal use still run the real `gh`. Skills point agents at a `ci_completed` reminder to wait on CI.
