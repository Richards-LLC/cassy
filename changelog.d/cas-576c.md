### Fixed — Antigravity

- **Antigravity conformance receipt validates after live daemon spawn** — Was: `spawn_workers_via_factory_daemon` stayed `not_covered` in the embedded Antigravity 1.5.26 receipt, leaving `validates_pin()` false until a real factory daemon spawned an `agy` worker. Now: the live daemon spawn of worker `eager-dolphin-55` passes `spawn_workers_via_factory_daemon` and marks the receipt `pass`.
