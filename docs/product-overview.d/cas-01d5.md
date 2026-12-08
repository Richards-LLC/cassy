## Core Concepts

- **Phase timings** — Each Commander launch (hub accept to the first sessions listing that holds the session), `cas update` (including a daemon reload phase) and reload (daemon re-exec, Reload Cassy, automatic MCP backend swap) records timed phases on its own machine in `~/.cas/timings.jsonl`. `cas timings` reads them back as medians per phase with the slowest phase marked, and `--from <ssh-host>` lines a second machine up beside the local one.
