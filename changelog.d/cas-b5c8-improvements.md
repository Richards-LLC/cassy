### Fixed — Commander

- **A pairing link opens under the address the browser reports** — Was: an origin typed as `https://PHONE.example:443` was stored and linked as typed, so the browser, which reports `https://phone.example`, could not pair with it. Now: the hub mints every pairing under the browser's own spelling (lowercase host, default port dropped), for `cas hub pair` and Commander's pairing dialog alike.
