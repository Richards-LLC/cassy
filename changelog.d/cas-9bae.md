### Fixed — Factory

- **Literal shell variables resolve in the workspace contract** — Was:
  `X="/allowed/dir"; ln -s a "$X/b"` was refused as a link with an unresolved
  shell variable, and `A="/path/tool"; "$A" --help` was refused as an
  unresolved shell executable whenever the command also held an `if`, `for`,
  `while`, `until` or `case`. An `env` or command prefix assignment, or one
  in a piped `{ }` group, also replaced the value the guard used afterwards,
  and after `X=` a `${X:=value}` default could send a write or executable
  somewhere the guard never judged. Now: a literal that a plain top-level
  assignment alone binds is judged at its real path, for links and
  executables, also beside a loop or conditional. A command-local, piped,
  quoted, defaulted or rebound value stays unresolved and refused.
