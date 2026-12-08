### Fixed — Hooks

- **Session start asks git once** — Was: each session start ran git about 30 times, asking the same two questions over and over, roughly a second of a 1.3 s hook on macOS. Now: a hook process asks each question once per directory, about 8 git runs, and every other hook event (tool calls, stops) sheds the same repeats.
