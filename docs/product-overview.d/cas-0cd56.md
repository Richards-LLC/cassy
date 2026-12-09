## Primary Journeys

An agent that polls CI with `gh run list`, `gh run view`, `gh run watch` or `gh api` reads through the shared conditional cache: an unchanged poll costs no GitHub quota and every agent on the machine shares one stored answer. The supervisor and worker skills name a `ci_completed` reminder as the way to wait on CI.
