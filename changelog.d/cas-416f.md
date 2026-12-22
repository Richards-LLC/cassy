### Changed — Factory

- **Codex reviewers keep their earlier instructions** — The new first-review instructions help Claude find more problems but did not help Codex, so each now gets the version it did better with, also when a review moves from one model to the other. A Codex rejection no longer has to list the areas it checked; a Claude rejection still does. `verification action=review_prompt` writes the Claude version and says so.
