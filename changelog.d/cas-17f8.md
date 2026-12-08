### Fixed — Hub

- **macOS hub restart no longer waits 10 seconds** — Was: `cas hub restart`, `cas hub service install` and every `cas update` ran `launchctl bootstrap` and then `kickstart -k`, which killed the job `bootstrap` had just started and made launchd hold the relaunch for its default 10 s throttle, so the hub was down about 10.2 s on every restart. Now: the restart runs `bootstrap` alone, which already starts the job, and the hub is back as soon as it can start.
