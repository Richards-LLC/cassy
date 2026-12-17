### Fixed — Factory

- **Literal shell variables resolve in the workspace contract** — Was:
  `X="/allowed/dir"; ln -s a "$X/b"` was refused as a link with an unresolved
  shell variable, and `A="/path/tool"; "$A" --help` as an unresolved shell
  executable. Writes, deletes, links, executables and `cd` also trusted values
  that a later reassignment, a conditional, an assignment-like argument, a
  command-local prefix, `read` or field splitting could change. Now: those
  decisions use one binding source. A leading run of `NAME=value` statements
  binds a literal value, which may name an earlier one, when the script
  defines that name nowhere else. An unchanged `$HOME` binds, `$PWD` binds
  inside that run, and `cd "$OLDPWD"` uses the known previous directory.
  `eval`, `source`, `export`, `read`, `for`, arithmetic, special-variable
  assignments and similar constructs leave the script unbound, so a variable
  write there is refused as unresolved. Credential-read checks are unchanged.
