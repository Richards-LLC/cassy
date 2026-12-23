### Fixed — Commander

- **Delivered replies keep their device receipt** — Was: when another daemon read held the shared database connection, a phone's receipt for a reply was logged as invalid and dropped, so the reply was sent again. Now: the receipt is saved as soon as the connection frees up.
