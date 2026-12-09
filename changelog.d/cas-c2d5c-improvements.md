### Fixed — Factory

- **A worker's status stays visible behind a notice backlog** — Was: with more than six unread daemon notices, a worker status or quiet note folded into `+N more` in the supervisor's turn-start digest yet was still marked surfaced, so its `need:` line was lost. Now: every row a worker or peer wrote is named by id and summary ahead of the daemon notices, which still fold after six, and the summaries shorten to keep the digest inside the hook body budget, which the rest of that hook's drains then share.
