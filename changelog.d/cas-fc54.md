### Fixed — Factory

- **Production database refusals name only access that exists** — Was: the
  refusal always told a worker to source `.env.cas-prod-ro`, even when its
  worktree had no read-only login. Now: it gives that command only when the
  file is there; otherwise it says no login is provisioned and sends the worker
  to the supervisor.
- **Staffing warns about privileged production work** — Was: a worker could be
  given a Vercel promotion or production migration with no notice, then block
  minutes later. Now: spawning, creating, assigning or transferring such a task
  warns the supervisor which steps workers cannot do. Nothing is refused, and
  every worker guard is unchanged.
