### Added — Commander

- **Create a pairing link from Commander** — Was: a read-only pairing link could only be made with `cas hub pair` in a terminal, which refuses an agent's context and cannot take a typed confirmation from a session pane. Now: from Commands, a verified operator device with `pane:input` confirms a dialog that names where the link opens and the read-only scopes, and sees the link and its QR in the conversation. The hub mints only read-only scopes for that device, records an audit row for every request, and `cas hub pair` still refuses agents.
