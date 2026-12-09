### Added — Factory

- **`epic_status` prints a measured ETA** — Was: supervisors quoted a finish time by guessing, and missed it when a verifier hold or a 15-minute CI round went uncounted. Now: `epic_status` prices each open child's queued CI rounds and open reviews at the median of every recorded run in the last 7 days and prints a per-child and epic-level time in Eastern 12-hour time, with the inputs labelled (for example "1 CI round at 14 min median, 1 review at 9 min median"). With fewer than five samples it prints "unknown" instead of a guess, and it reads only local records.
