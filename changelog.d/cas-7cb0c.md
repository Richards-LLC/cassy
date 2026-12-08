### Fixed — Releases

- **Release notes draft no longer blocks the next merge** — Was: the notes draft written in the main checkout stayed there, untracked, after the release committed it, so the next merge into main refused until someone moved the file aside. Now: the cut removes the local draft once the committed copy is identical; a draft that differs is kept.
