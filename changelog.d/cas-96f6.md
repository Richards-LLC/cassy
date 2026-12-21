### Fixed — Factory

- **Unrelated merges skip repeated builtin history scans** — After one branch changed a skill, later branches from the same base could hold the merge lock while rebuilding an unchanged ledger. Cassy now skips those scans while preserving edits made during merges and revisions later reverted.
