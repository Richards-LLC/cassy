## Core Concepts

- **Known limit (pre-merge review)** - A reproduced correctness or safety finding that does not block a merge: a narrow tail (`triage.likelihood` `needs_concurrency` or `needs_outage`), or, on a repair review, a new finding in code unchanged since the prior reviewed head that is neither an unresolved prior blocker nor labelled `triage.regression`. Cassy stores it as a warning on the verdict and passes it to the next review as `review.known_limits`.
