## Core Concepts

Factory notice classification now routes `task_closed` right after a landed merge, `factory_binary_skew`, and duplicate overlapping stall alerts (`worker_stalled`, `progress_stalled`, `supervisor_stalled`) for an already-alerted subject to inbox-only `state:<kind>` rows, and `cas scorecard` reports each inbox-only kind separately under `inbox_notices_by_kind`.
