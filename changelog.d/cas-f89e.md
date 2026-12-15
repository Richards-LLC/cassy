### Fixed — Factory

- **HTTP tests on macOS** — Label a task `local-server-test` before assigning it to a dedicated Claude worker. Fixtures can then listen on an ephemeral port. Specify a loopback address because the sandbox also permits wildcard listeners.
