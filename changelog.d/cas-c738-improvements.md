### Fixed — Update

- **`cas update --verbose` keeps its timings when it installs a release** — Was: the installed binary's post-install refresh was started without `--verbose`, so the per-project table and phase timings were dropped on any update that downloaded a release. Now: the flag is passed to the installed binary, so the summary and timings print the same as on an update with nothing to download.
