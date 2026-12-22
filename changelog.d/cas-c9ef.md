### Fixed — Factory

- **A slow or leaky test no longer fails a passing worker check** — Was: when nextest reported `118 passed (1 slow)` or `(1 leaky)`, the check exited 1 without a receipt and blamed the log path. Now: slow and leaky passes count as passes, and a run with a failed, timed-out or retried test is refused with nextest's own summary in the message.
