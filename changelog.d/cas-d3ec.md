### Fixed — Factory

- **An idle factory no longer churns its cleanup queue or Codex session folders** — Was: every control tick (about 100 a second per project) recreated `.cas/worker-cleanups`, reopened its lock file and listed the queue, and each Codex transcript lookup walked the whole `~/.codex*/sessions` tree and reopened up to 200 rollouts; on macOS this kept `fseventsd` near 100% CPU. Now: the queue is read again only after it changes, and session lookups list only changed folders and remember each rollout's first line.
