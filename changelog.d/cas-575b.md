### Fixed — Cloud pull

- **A pulled task no longer replaces text that was not backed up** — Was: Cloud's
  version was saved first, so when the backup copy failed the local text was gone.
  Now: the local text is backed up first, and a failed backup leaves the task
  unchanged and names it.
- **Another project's row cannot be published as ours** — Was: when a pulled row
  named no project and marking it as unowned failed, the row stayed unmarked and
  its next push claimed it for this project. Now: the mark is saved first, and
  without it the row is not saved and is reported. When the row later proves to
  be ours, what was queued for it while it was marked is dropped.

### Fixed — Cloud sync

- **A memory, rule or skill is saved together with its push** — Was: when the push
  could not be queued the save still succeeded, and the next full pull replaced
  the edit. Now: both are saved or neither is, and the error says nothing was
  saved and how to repair the queue. Projects that keep memories and rules as
  Markdown files still save, and log a warning.
- **A rule file that cannot be updated no longer fails the save** — Was: the
  command failed although the rule was saved, and its push was not queued. Now:
  the push is queued and the file problem is logged as a warning.
