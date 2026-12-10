### Changed — Cloud sync

- **Per-turn spend now reaches Cloud** — Was: Cassy cleared a turn's model, effort, harness, lane and cached-token spend before syncing because Cloud's turn allowlist refused it, so fleet reports could not split cost across machines (GH #2420). Now: a synced Turn event carries its `spend`; when Cloud still refuses it, the turn is resent once without `spend` and the lane moves on, so no deploy order is needed and nothing parks.
