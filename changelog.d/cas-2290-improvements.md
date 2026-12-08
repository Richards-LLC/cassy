### Fixed — Worker status

- **Another turn's late records no longer count for the latest turn** — Was: a reaction or completion with a different turn id, appended after the latest start, was shown as that turn's. Now: records naming another turn are skipped; records without a turn id keep the positional rule.
- **Liveness keeps the first record of an aligned tail** — Was: a 256 KiB tail that began exactly on a line boundary lost its first record. Now: that record is kept; only a line the window actually cut is dropped.
