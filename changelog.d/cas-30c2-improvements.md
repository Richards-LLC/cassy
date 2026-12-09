### Fixed — Factory delivery

- **A parked delivery's green tip now reaches the supervisor even when its push was not adopted** — Was: the five-minute "green and unmerged" notice only read a branch tip equal to the task's recorded anchor, so a push the follow-up refused (a sibling lease or a commit naming another task) left the anchor behind and its green tip sat unmerged with no notice. Now: the notice reads the branch's published tip; branch ownership and the one-notice-per-task-and-tip rule are unchanged, and the anchor still advances only behind its attribution guards.
