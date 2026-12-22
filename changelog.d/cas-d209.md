### Fixed — Tasks

- **An edit made while a task is being started or closed is kept** — Was: a
  start, close, claim or cancel wrote back every field from the copy it had read
  earlier, so a title, description or acceptance-criteria edit made in between
  answered success and then disappeared. Now: a save writes only the fields that
  action changed, and both changes stay. If both sides changed the same field to
  different values, the later save is refused and names the field. Starting a
  task that was given to someone else in the meantime is refused too.
