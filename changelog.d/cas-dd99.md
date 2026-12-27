### Added — CI audit

- **CI audit lists runs stuck in GitHub's queue** — Was: `cas ci audit` read only
  runs created in its window, so a run queued for weeks never showed. Now: it
  lists every run queued over 24 hours, whatever its date, with ids and age, or
  says "unknown" when the queue was not read.
