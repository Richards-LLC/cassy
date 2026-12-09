### Fixed — Factory

- **`worker_status` and `cas doctor` say when the by-agent GitHub spend line is cut off** — Was: with more than eight agents active, the "by agent" line silently left the rest out. Now: it ends with "+N more" for the agents it did not list, and the call totals beside it are unchanged.
- **`watch -n 30 'gh pr checks 812'` gets the H-58 CI poll notice** — Was: a quoted command handed to `watch` was read as one word, so no notice appeared while it spent the shared GitHub quota. Now: the quoted command is read like any other and gets the same notice; the call still runs.
