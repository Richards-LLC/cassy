### Fixed — Factory

- **CI reminders** — Was: duplicate watches could wake the same subscriber twice, peer hosts could watch another host’s deliveries, and a cancelled run could appear successful. Now: only the worker’s host arms delivery watches. Each subscriber gets one wake per commit and workflow for each new run or attempt, with GitHub’s conclusion.
