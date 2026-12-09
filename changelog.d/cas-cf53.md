### Fixed — Factory merge

- **A queued merge reports exactly one outcome** — Was: a review retired just before its merge queued sent no outcome, and two approvals for one queued merge could report both a refusal and a landing; the queued-merge marker file was never removed. Now: the marker is claimed once, so a retirement noticed as the merge queues is reported, a second approval stands down, and the marker is deleted once the outcome is published.
