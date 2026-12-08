### Fixed — Commander

- **New sessions launch without waiting on your shell** — Was: every launch ran your login shell twice to read its PATH, about 6 s on a Mac whose dotfiles load nvm, and the picker ran it three more times; a probe killed at 3 s silently dropped the PATH. Now: the hub reads the login-shell PATH once in the background (started with the hub, refreshed every 5 minutes, up to 20 s allowed) and every launch and picker open reuses it without waiting.
