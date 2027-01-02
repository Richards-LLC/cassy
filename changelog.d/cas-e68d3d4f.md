### Added — Skills

- **Agents find what is filling a disk without scanning it** — Was: a low-disk check could spend minutes
  walking directories while builds waited. Now: supervisors, workers and standalone agents on macOS and Linux
  share one `cas-disk-space` skill that checks live free space, then reads the existing Duc index. They check
  only the directories they need when the index is missing, stale or incomplete.
