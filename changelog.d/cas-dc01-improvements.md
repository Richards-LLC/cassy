### Fixed — Factory

- **A retry record for a task that already moved on is dropped even when its merge had landed** — Was: a stale automatic CI merge retry whose delivery had landed stayed armed forever when no live supervisor could take it over. Now: the retry runner drops any record whose task is no longer awaiting merge at the recorded commit, landed or not.
