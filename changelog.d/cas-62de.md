### Fixed — Factory

- **Faster incoming peer messages** — Factory daemons can receive new Cloud messages during a bounded claim and hand them to the prompt queue between data refreshes. The mailbox uses sender hostnames supplied by Cloud directly.
