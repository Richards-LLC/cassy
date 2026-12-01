### Fixed — Factory

- **Separate Vitest process failures from assertion failures** — Worker-check shows the child status even when Vitest writes no usable JSON, and keeps a passing JSON report for diagnosis if the process exits unsuccessfully.
