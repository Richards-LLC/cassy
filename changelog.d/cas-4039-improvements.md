### Fixed — Commander

- **A Commander `!` shell command no longer makes an idle Claude session read busy** — Was: the bash input and output records Claude writes after a `!` command counted as a new model turn, so the earlier completion was discarded and a second `!` command (or a slash control) was refused or queued until an unrelated turn finished. Now: both bash records are skipped like slash-command records, so the session stays idle after a shell command, while a genuine later user message still reads busy.
