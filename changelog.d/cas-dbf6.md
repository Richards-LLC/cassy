### Fixed — CI

- **The fast-rows drift test no longer trips over Python cache files** — Was: the test's fixture repository committed `__pycache__`, so a check that wrote a cache file at the wrong moment made the next checkout fail and stopped a landing. Now: the fixture ignores Python cache files, as the real repository does.
