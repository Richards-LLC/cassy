### Fixed — Factory daemon

- **Spawn-queue rows for ended sessions are cleaned up after they are reported** — Was: a queued row was reported at 60 s but only became an orphan at 24 h, and the report deduplication hid it from the orphan check, so the row leaked until the daemon restarted and a failed cleanup could not retry. Now: only the repeat notice is suppressed; reported rows still reach the orphan check, and a failed cleanup retries on the next scan.
