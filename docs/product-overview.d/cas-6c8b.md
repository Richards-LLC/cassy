## Core Concepts

Cloud sync can recover a parked task whose base revision predates a teammate's
notes, even when the local incremental pull cursor has passed that Cloud row.
One full scoped pull replays the local park onto Cloud's current fields and
unions notes. A close, review or hold for the same delivery is adopted. The
same sync retries only the reconciled task writes, so another
machine can read the parked branch without an additional sync on the builder.

A different delivery anchor, newer cycle or explicit rework stays in the conflict
journal. A row that Cloud does not return remains queued with a named recovery
action. Subsequent pulls continue reporting unresolved task IDs without repeating
the full inventory until another rejection or explicit retry.
