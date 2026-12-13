### Fixed — Commander

- **Resume clears the selected supervisor's standby state** — The daemon
  restores held workers and lets eligible worker messages wake the supervisor
  again, even if the Resume message starts no turn in the harness.
