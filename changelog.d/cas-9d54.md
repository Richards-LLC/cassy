### Fixed — Factory

- **Finished workers give their build space back** — Was: a stopping worker tried once to release its build slot. If any process was still using it, the slot stayed assigned and its disk space was locked until someone removed the checkout by hand. Now: the 15-minute sweep and every disk cleanup try again, and slots that are already stuck are released too. A slot is kept while its worker is alive, its task is open, or its checkout has uncommitted or unpushed work.
- **A kept slot says what holds it** — Was: "live output or unavailable process evidence". Now: the process id, its command and how it uses the slot.
- **A build waiting for disk space says why** — Was: when cleanup freed nothing, builds waited without a cause, and the supervisor heard after 20 minutes. Now: the wait message names the three largest caches and why each is kept. The supervisor hears after 5 minutes if nothing is building.
- **Live test runs and servers are not treated as orphans** — Was: cleanup could list a live worker's detached test run, or a running session's registered server, as an orphan process and stop it. Now: both are left alone while their worker or session is alive.
