### Fixed — Cloud pull

- **A pulled task no longer replaces text that was not backed up** — Was: Cloud's
  version was saved first, so when the backup copy failed the local text was gone.
  Now: the local text is backed up first, and a failed backup leaves the task
  unchanged and names it.
- **Another project's row cannot be published as ours** — Was: when a pulled row
  named no project and marking it as unowned failed, the row stayed unmarked and
  its next push claimed it for this project. Now: the mark is saved first, and
  without it the row is not saved and is reported.
