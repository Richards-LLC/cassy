### Fixed — Factory

- **Literal shell variables resolve in the workspace contract** — Was:
  `X="/allowed/dir"; ln -s a "$X/b"` was refused as a link with an unresolved
  shell variable, and `A="/path/tool"; "$A" --help` as an unresolved shell
  executable. Writes, deletes, links, executables and `cd` also trusted values
  that a later reassignment, a conditional, an assignment-like argument, a
  command-local prefix, `read`, field splitting, a background job, a
  `${NAME:=...}` default or a builtin such as `printf -v`, `alias` or `shopt`
  could change, and a credential read missed the value before a command-local
  prefix. Now: those decisions use one binding source. A leading run of
  `NAME=value` statements binds a literal value, which may name an earlier
  one, when the script defines that name nowhere else and every statement is
  in the supported grammar. Beside a background job only a `;`- or
  newline-terminated assignment binds. A variable command word must resolve
  to a path, and the test commands `[` and `[[` keep the binding. An unchanged `$HOME` binds, `$PWD` binds inside that run, and
  `cd "$OLDPWD"` uses the known previous directory. Assigning a name bash
  sets or reads, or an unclean child shell invocation, leaves the script
  unbound, and an unresolved `$` root stays unresolved after `cd`.
  Credential reads keep both values around a command-local prefix.
