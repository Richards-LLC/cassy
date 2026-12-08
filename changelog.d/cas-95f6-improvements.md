### Fixed — Quality ledger

- **A recovered wake keeps its task** — Was: replaying a retired agent's old turns wrote the notice detail without the task the original turn was recorded under, so its spend moved to "(no task)" in the ledger report. Now: the detail row keeps the original turn's task.
