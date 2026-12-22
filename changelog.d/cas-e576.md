### Fixed — Factory

- **The cleanup report keeps every line within 79 characters** — Was: when the short report was cut to size, `...` was added to the last line, so a line that was already full grew to 82 characters. Now: `...` goes on its own line, here and in the other short reports cut the same way.
