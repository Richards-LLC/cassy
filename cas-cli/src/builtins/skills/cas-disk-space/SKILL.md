---
name: cas-disk-space
description: Use when a disk is low or full, a build fails for lack of space, or someone asks what is using space on macOS or Linux.
metadata:
  managed_by: cas
---

# Find what is using disk space

Live free space comes from `df`. Directory sizes come from an existing Duc index
when one covers the path, because recursive scans take minutes and compete with
running builds.

1. **Measure the affected volumes.** Run `df -k "$path"` for the path that is
   short of space and for each cache or build root it uses, since those may be on
   other mounts. If a path is missing, use its nearest existing parent. Keep the
   numbers for step 5.
2. **Check the index.** Skip to step 4 if `duc` is not installed or the database
   is not readable. Do not install anything or use elevated access.

   ```sh
   db="$HOME/.cache/cas-duc/index.db"
   duc info -b -d "$db"
   ```

   Each row gives a local timestamp and an indexed root. Use a root only if it is
   on the affected volume, still exists, and is within the host's freshness
   window (two hours if the host sets none).
3. **List the largest directories.** Set `root` to a listed root or a directory
   below it, then repeat on a large child if you need more detail.

   ```sh
   duc ls -b --dirs-only -d "$db" "$root"
   ```

   Prefer this to JSON. If you need structured output, run unfiltered
   `duc json -d "$db" "$root"` on a small subtree and validate it: on Duc 1.4.6,
   `-x` and `-s` can emit invalid JSON.
4. **Fill gaps with targeted checks.** When Duc is missing or fails, or a root is
   stale or not covered, run `du -skx "$dir"` only on the specific directories
   you need. Do not rebuild the index, or run `find` or `du` across a home
   directory or volume. In a factory, one agent does this and shares the result.
5. **Report, then clean up only if authorized.** Give live free space, the
   largest directories, and the index age and roots covered. Call the sizes
   estimates: an index can omit paths and lag behind changes.

   A size never authorizes deletion. Before removing anything, run the existing
   live checks for ownership, age, locks, open files, task status, unpublished
   evidence and protected paths. Workers report candidates to the supervisor
   unless the task already authorizes the cleanup. Afterwards, rerun the same
   `df -k` commands and report the change in free space as the gain.
