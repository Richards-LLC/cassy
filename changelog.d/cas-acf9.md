### Fixed — Factory

- **A task on an epic lane that trails trunk now spawns** — Was: a spawn refused a task pinned to its epic lane with `SPAWN_TARGET_STALE` once trunk was more than one commit ahead of the lane, and retargeted an empty lane's task to trunk, so a refresh task or a fresh child needed a temporary retarget to trunk that could ship epic work there. Now: only a deleted lane or a retired epic's lane is refused or moved; a live lane spawns as it is, and the spawn receipt reports how many commits it is behind trunk.
