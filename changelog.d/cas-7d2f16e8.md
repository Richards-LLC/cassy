### Fixed — OpenCode

- **Cassy's guards apply to OpenCode workers and supervisors** — Was: only Slack
  calls were checked, so an OpenCode worker could push to `main`, write a
  protected file or write outside its worktree. Now: every shell command and file
  edit is checked first, by the same guards as on the other harnesses, and a
  refusal gives the same reason.
- **A guard that cannot answer refuses the call and says so** — Was: after 3
  seconds an OpenCode call was refused with advice about Slack. Now: it waits up
  to 2 minutes, as the other harnesses do, and the message names Cassy's guard.
- **An indented patch header no longer slips past the file guards** — Was: a
  patch line such as `  *** Add File: path` was applied by the harness and not
  seen by the guard. Now: it is checked like any other write.
