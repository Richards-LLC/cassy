### Fixed — Factory merge

- **An approval that begins before its merge queues no longer races the queued continuation** — Was: a daemon-owned approval that started before the queued-merge marker was recorded claimed nothing, so the continuation the marker then scheduled could run the same merge and report a refusal beside the landing. Now: every continuation claims the merge with one exclusive claim file whether or not the marker exists yet, the loser publishes nothing, and the marker is deleted with the one published outcome.
