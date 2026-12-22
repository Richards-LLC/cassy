### Changed — Reviews

- **Review remarks no longer become tasks** — Was: every review with a
  non-blocking remark filed a "Review improvements" task, and most were
  cancelled unread. Now: the remarks stay in the verdict and no task is filed,
  in every project.
- **One list of review remarks per release** — Was: `cas qa polish` read one
  epic and only each task's newest review. Now: `cas qa polish --range
  v5.18.0..HEAD` lists the remarks from every review in the release, most
  serious first, with file and line.
