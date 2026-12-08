### Fixed — Factory

- **`worker_status` lists live workers first** — Was: the default view printed dead rows, supervisors and peers ahead of the roster and cut the output at its size limit, so a factory with many dead rows showed no live worker at all (only `summary_mode` and `full` did). Now: every live worker and its task print directly under the scope header and are never cut; dead rows collapse to one `Not live (N)` line below them, and only the context after the roster stays bounded.
