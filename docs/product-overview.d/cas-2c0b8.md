## Core Concepts

- **CI watcher** - each factory daemon's low-frequency GitHub Actions reader; daemons on one machine share one run list per repo, unchanged answers come back as free 304s, and it answers every `ci_completed` reminder, so agents never poll CI themselves.
