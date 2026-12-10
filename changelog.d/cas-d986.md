### Fixed — Commander

- **The new-version fireworks wait for the update to settle** — Was: the release show started the moment a machine first reported a newer version, while Commander was still reconnecting to the new build, so a single shell played over the churn and skipped. Now: the show starts about 30 seconds after the version is first reported, a reload inside the wait still plays it once, and it is a full show of eight shells over about six seconds.
