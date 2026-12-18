### Fixed — Factory

- **Supervisor auto-clear deferral and handoff receipt size cap** — Was: automatic
  supervisor context clear could fire while a delivered operator ask was still
  unanswered or a release reconciliation lock was held, and handoff receipts
  could grow to 200–700 KB. Now: auto-clear defers within a 15-minute bound
  while an operator ask is unanswered (still firing once answered or when the
  bound expires, while respecting active merge and release locks), and both
  auto-clear and session-end handoff receipts enforce a 64 KiB cap while
  preserving open operator asks, active tasks, and live workers.
