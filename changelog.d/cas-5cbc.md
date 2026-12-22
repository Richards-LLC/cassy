### Fixed — Factory

- **Landing runs start sooner after built-in skill changes** — Rebuilding the shipped-skill history file took 150 seconds for every delivery that touched a built-in, before the next landing run could start. It now takes about 6 seconds and writes the same file.
