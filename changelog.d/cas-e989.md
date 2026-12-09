### Added — Factory

- **Cassy now watches its own footprint and pages you after 10 minutes over budget** — Was: runaway loops (a process storm, a write churn under `.cas`, an orphaned child, CPU burn, an exhausted GitHub budget) ran silently for days. Now: one factory daemon per machine samples each minute what Cassy's own processes start, write and spend in CPU, how many GitHub core requests are left and which processes outlived their Cassy parent; a metric over its budget for 10 minutes sends one operator alert naming the process, the rate and the budget, and `cas doctor` shows it until it recovers. GitHub refusals and the doctor's GitHub line now say "rate limited until <time>".

- **Sampling adds no subprocesses or API calls** — The watchdog reads the process tree in-process and uses the remembered GitHub core budget. Sampling starts no commands and makes no GitHub requests; a missing budget is shown as unknown.
