# Reconcile rejected task revisions during sync

Cloud sync can recover a parked task whose base revision predates a teammate's
notes, even when the local incremental pull cursor has passed that Cloud row.
One full scoped pull rebuilds the task payload from canonical local state and
unions notes. The same sync retries only the reconciled task writes, so another
machine can read the parked branch without an additional sync on the builder.

A competing close, cancellation or rework decision is retained in the conflict
journal. A row that Cloud does not return remains queued with a named recovery
action. Subsequent pulls continue reporting unresolved task IDs without repeating
the full inventory until another rejection or explicit retry.
