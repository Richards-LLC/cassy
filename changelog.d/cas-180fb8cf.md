### Fixed — Commander

- **Files still download after a hub restarts** — Was: Commander kept using
  a reply file's old access ticket after that machine's hub restarted, so the
  file was refused until the page was reloaded. Now: it asks for a new ticket
  when the machine reconnects.
