### Fixed — OpenCode

- **Cassy's guards apply to OpenCode workers and supervisors** — Was: only Slack
  calls were checked, so an OpenCode worker could push to `main`, write a
  protected file or write outside its worktree. Now: every shell command, file
  read and file edit is checked first, by the same guards as on the other harnesses, and a
  refusal gives the same reason.
- **A guard that cannot answer refuses the call and says so** — Was: after 3
  seconds an OpenCode call was refused with advice about Slack. Now: it waits up
  to 2 minutes, as the other harnesses do, and the message names Cassy's guard.
- **A patch cannot write a protected file, on Codex too** — Was: a patch could
  add or change `.env`, and an indented `*** Add File:` line was not checked at
  all. Now: both are refused like any other write.
- **An OpenCode agent's paths stay on this computer** — Was: with OpenCode's
  experimental machines feature on, a path such as `local:/etc/x` passed the
  guards. Now: Cassy starts its OpenCode agents with that feature off.
