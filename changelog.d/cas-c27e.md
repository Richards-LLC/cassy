### Fixed — CI

- **Suite archive build survives the cas compile** — Was: the hosted suite archive build died with "The runner has received a shutdown signal" (exit 143) when the one `cas` compile peaked at 13-15 GB on a 16 GB runner; three kills in two days, each a manual rerun. Now: the job adds a 16 GB swapfile before compiling, so that compile pages out instead of killing the runner.
