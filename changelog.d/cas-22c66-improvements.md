### Fixed — QA

- **The QA impact gate blames the right file for a validation problem** — Was: a validation problem was traced to a bug family file by parsing its subject text, so a journey whose id spelled `bug_families.<key>` was blamed on that family file and its journeys.yaml warning disappeared. Now: validation records which bug family a problem came from, and the warning names journeys.yaml or the family file by that record alone.
