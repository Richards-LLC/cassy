### Fixed — Factory

- **Preview-only repositories can merge again** — A repository whose only check is a finished deployment preview, such as Vercel Preview Comments, had every code merge refused as unvalidated. Cassy now treats a complete list of finished previews like a repository with no test checks: the merge proceeds with an advisory note and never reports the preview as passing tests. Any other check, an unnamed or unfinished check, skipped tests, an incomplete or unreadable check list and branches that require a landing receipt still block.
