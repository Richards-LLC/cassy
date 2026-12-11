### Fixed — Factory

- **`peer_transcript` reads a supervisor's own worker** — Was: a supervisor naming one of its workers, an agy worker included, got "no matching own-account supervisor peer; nothing sent", so a worker's recent records could not be read. Now: it names the worker (current session only) and gets the same redacted, 8 KB-capped excerpt back at once, from that worker's own harness transcript. A worker of another factory session is still not reachable.
