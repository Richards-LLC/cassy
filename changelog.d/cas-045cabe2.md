### Added — Commander

- **The hub serves the Hitchhiker's Guide project directory** — Was: a paired device could not reach the Guide. Now: it can list projects, filter them by internal or client, read an entry with its current drift and preview an import from a project registered on that machine. Adding or editing an entry needs the `factory:operate` permission and is recorded in the hub's audit log. Requests name a project by its Cassy key or its git remote, never by a path.
