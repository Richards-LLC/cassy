### Fixed — Factory

- **Literal shell variables resolve in the workspace contract** — Was:
  `X="/allowed/dir"; ln -s a "$X/b"` was refused as a link with an unresolved
  shell variable, and `A="/path/tool"; "$A" --help` was refused as an
  unresolved shell executable whenever the command also held an `if`, `for`,
  `while`, `until` or `case`. The guard also judged a later `"$X"` at a value
  bash never kept there: one from a prefix assignment (`X=v cmd`) or a
  pipeline element (`X=v | cat`), a single-quoted `$` read as another
  variable, or a value a `${X:=value}` default could replace after `X=`. Now:
  link operands and executables are judged at the literal path the earlier
  assignment gives them, also beside a loop or conditional; a prefix or
  pipeline assignment leaves the earlier binding in place; and a quoted `$`,
  a default expansion, a piped compound command or a later loop pass leaves
  the name unresolved and refused. Comments and quoted text never count as
  default expansions.
