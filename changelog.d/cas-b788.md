### Fixed — CLI

- **`cas sync agents-md` works in a busy repository** — Was: it searched every
  folder, so one that another process deleted mid-search failed the command
  with "No such file or directory" and no path. Now: in a git repository it
  reads the `CLAUDE.md` files git tracks, plus an untracked one in the current
  folder. A tracked file that is missing still fails, and every error names
  its file.
