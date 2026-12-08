## Core Concepts

- **Phase timings** — Each Commander launch, `cas update` and daemon reload records timed phases on its own machine in `~/.cas/timings.jsonl`. `cas timings` reads them back as medians per phase with the slowest phase marked, and `--from <ssh-host>` lines a second machine up beside the local one.
