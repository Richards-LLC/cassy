### Fixed — Task close

- **A branch that moves during a close no longer corrupts the remembered ancestry answers** — Was: the close resolved a branch name to a commit for its cache key, then asked git about the name, so a branch that moved in between stored another commit pair's answer under that key. Now: when the name resolves, git is asked about the resolved commits, so the stored answer is always for the pair named by its key.
