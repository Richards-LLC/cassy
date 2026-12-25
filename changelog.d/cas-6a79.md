### Added — CI audit

- **CI audit flags changes that landed before CI finished** — Was: finding a
  merge that beat its own required checks meant comparing times by hand, and a
  later green rerun hid it. Now: `cas ci audit` names each pull request or
  direct merge whose required check was pending, red or missing on its exact
  commit when it landed, and lists the landings it could not judge.
