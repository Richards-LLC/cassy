### Fixed — Merge

- **A cancelled heavy-slot probe run no longer stops a merge on green CI** — Was: when fewer than two heavy slots picked up the "Linux CI slot probe" run, the cancelled probe checks on the delivery SHA read as cancelled code CI, so the merge and its automatic retry stopped with "CI was cancelled" even though the real CI run was green. Now: check runs of the slot-probe workflow are left out of the CI verdict by workflow, so a cancelled or failed probe never holds a merge, while a cancelled CI run still does.
