### Fixed — Factory

- **`cas update` no longer reports a live daemon as needing relaunch on a busy host** —
  Was: the per-session update timeout started before the session listing and
  the daemon's Welcome, so on a loaded machine it could run out before the
  re-exec request was even sent, and a current daemon was reported as
  `relaunch_required`. Now: the timeout bounds only the wait for the daemon's
  answer and starts once the request is written; the listing, the Welcome and
  the request write share a separate 60-second handshake bound.
