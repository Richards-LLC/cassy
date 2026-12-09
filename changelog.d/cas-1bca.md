### Changed — Factory

- **Keep review approval across a clean catch-up merge** — Cassy keeps the original verifier approval when the worker merges the delivery target and the reviewed source patch stays identical. The new tip needs green lane CI. Conflicts and source edits still require a fresh review.
