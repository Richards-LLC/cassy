### Fixed — CI

- **Commander journeys run on hosted runners, not prowl's Mac slots** — Was: main-push runs sent the two journey shards to the `cas-mac-runner` slots whenever one started a probe within 60 s, and 57 of 230 completed shard jobs failed there (24.8%, 40 of 113 main-push runs, 21–28% on each of the four slots), on a different test each time. Now: `ci-diff` no longer probes, the shards run on `ubuntu-latest` (0 of 14 failed there, median 5.2 min against 8.0 min on the slots), and `scripts/mac-ci-route.sh` and the Mac probe job are gone.

<!-- ci-jobs-removed: mac-ci-runner-probe.yml:probe -->
