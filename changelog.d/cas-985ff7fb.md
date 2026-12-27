### Changed — Factory

- **Task creation keeps moving** — Was: similar tasks, competing epic plans and unavailable Cloud inventory required a retry. Now: the create receipt reports overlaps and any missed Cloud check.
- **Fewer supervisor overrides** — Was: reassigning another worker’s task, landing a standalone task without a target and stopping a clean worker mid-task required flags. Now: registered supervisors can reassign with an audit note, standalone work defaults to the configured trunk and clean, pushed workers can stop. Epic lanes and unsaved work stay protected.
- **Longer task notes** — Was: notes defaulted to 1,500 characters. Now: the default is 4,000. Set `factory.note_max_chars` to choose another limit.
