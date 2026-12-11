### Fixed — Merge guard

- **A raw merge warning names the verifier hold even when CI is also pending** — Was: when a delivery PR's checks were still running or red and its verifier had not approved, the pre-tool warning showed only the CI line and dropped the task, dispatch and verifier state. Now: the one-line warning carries the verifier hold first and the CI line after it.
