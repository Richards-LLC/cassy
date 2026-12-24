### Fixed — Deliverables

- **A timed-out capture returns when its budget ends** — Was: `cas deliverable capture` stopped its work at `timeout_secs`, then waited for the disk to flush `pairs.json`, so on a busy disk a 2 s budget took 8.6 s. Now: it stops the slow process, removes its private checkout, writes the manifest without waiting for the flush and returns.
