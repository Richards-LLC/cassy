### Fixed — Factory

- **Workspace contract resolves a variable set to a literal path earlier in
  the command** — Was: `X="/allowed/dir"; ln -s a "$X/b"` was refused as a
  link with an unresolved shell variable, and `A="/path/tool"; "$A" --help`
  was refused as an unresolved shell executable whenever the command also held
  an `if`, `for`, `while`, `until` or `case`; and after `X=` a
  `${X:=value}` default could send a write or executable somewhere the guard
  never judged. Now: link operands and executables are judged at the literal
  path the earlier assignment gives them, also beside a loop or conditional,
  while a name a later loop pass or a default expansion can rebind stays
  unresolved and refused.
