### Fixed — Search

- **Search index disk use stays bounded** — Was: the unified search index kept
  segment files that neither of its metadata files listed, so nothing ever
  deleted them (17.78 GiB in one project), and it gained one searchable segment
  per write because finished merges were thrown away. A long-running server or
  daemon rewrote the index's file list from the copy it read at start-up, which
  dropped files another process had registered, and every writer released its
  lock while its merges were still writing. Now: each write reads the file list
  under the writer lock and keeps that lock until its merges finish, so retired
  files are deleted and segments merge. The next write also removes segment
  files that neither metadata file names once they have been untouched for an
  hour; live, pending and newer files are left alone.
