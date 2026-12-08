### Fixed — Factory

- **A repair pushed to a parked delivery reaches the supervisor** — Was: a worker's push to the branch of an awaiting_merge task changed nothing until someone retried a close, and the CI wake stayed bound to the old tip, so a green repair sat 13 to 37 minutes unnoticed. Now: the factory daemon moves the delivery to the pushed tip, re-arms its review and CI watches, and wakes the supervisor once naming the task and tip; a parked tip that stays green for over five minutes with no merge attempt wakes the supervisor once too.
