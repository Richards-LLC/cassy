### Fixed — Factory

- **Guards see the program behind any `env` entry** — Was: after `env fixture-key=x`, whose name is not a shell identifier, guards took the entry for the program and missed the build or in-place edit that followed. Now: every `NAME=value` operand of `env`, including inside `env -S`, is skipped and the real program is judged.
