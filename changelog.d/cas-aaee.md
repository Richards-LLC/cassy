### Fixed — Release

- **A release reuses the macOS binary the merge push builds** — Was: the merge push only seeded caches and uploaded no macOS archive, so every release's macOS lookup waited out the Linux prebuild (11–16 min), found nothing and then built macOS from scratch after it; the lookup's decline said only that no copy was live. Now: a main push that moves the cas-cli version compiles and uploads the macOS archive, the release lookup adopts it and the fallback build is skipped; when nothing is found the decline names the missing archive and how many runs were checked.
