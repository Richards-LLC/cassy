### Fixed — Commander

- **Chart fences with a non-string kind fall back to the code block** — Was: a chart whose `kind` was an array such as `["line"]` hid the source and drew disconnected points labelled as a bar chart. Now: only the exact strings `line` and `bar` draw a chart; anything else stays selectable source.
