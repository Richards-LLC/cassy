### Changed — Update

- **`cas update --all-projects` refreshes several projects at once** — Was: the sweep refreshed each discovered project one after another, about 2.5 to 2.8 seconds each, so a host with 32 projects waited over a minute. Now: up to four projects (or `CAS_UPDATE_JOBS`, 1 to 16) refresh at once, each in its own worker process, and a project whose worker fails is refreshed in the sweep itself. `cas update --verbose` prints how long each project's migration, index, skills, membership and cloud phases took, and how long the whole sweep took against running one after another; `--json` carries the same seconds as `phase_seconds` and `timing`. `CAS_UPDATE_JOBS=1` restores the one-after-another sweep.

### Fixed — Cloud

- **A login file is replaced whole** — Was: saving `cloud.json` rewrote it in place, so a second process reading it mid-write could see a truncated login. Now: it is written beside the file and renamed over it, and a symlinked `cloud.json` keeps pointing where it did.
