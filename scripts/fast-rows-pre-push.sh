#!/bin/sh
# Retired: pushes run no Cassy checks. Worker guards installed before the
# removal hold a private copy of the old pre-push hook, which refuses the push
# unless this file exists and is executable. Delete it once no worktree has
# <git-dir>/hooks-cas-guard/pre-push-project-hook naming it.
exit 0
