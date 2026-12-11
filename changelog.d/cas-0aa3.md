### Fixed — Factory daemon

- **Idle daemon stops re-reading unchanged repo facts** — Was: every 60 s poll re-spawned git for the origin URL (two ways), the toplevel and HEAD, and the progress watchdog listed release-train refs with nothing waiting, so the quiet-factory soak sat on its 6 spawns/min budget. Now: the daemon reuses git's answers for ten minutes, reads HEAD from the checkout, and lists lane refs only while work is waiting.
