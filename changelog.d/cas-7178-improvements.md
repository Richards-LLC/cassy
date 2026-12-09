### Fixed — Independent QA status

- **A parked delivery gets its `cassy/independent-qa` status again** — Was: with `qa.github_status` on and the context required, a fresh delivery never got the status, because only a recorded QA round or a waiver published one and parking no longer opens a round, so its PR could not merge. Now: parking a pushed delivery publishes `success` ("not required") on its tip.
