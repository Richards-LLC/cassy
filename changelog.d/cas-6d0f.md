### Fixed — Factory

- **Literal prefixes reach their child shell** — Was: the workspace guard refused `X=src bash -c 'printf x > "$X/new.rs"'` as an unexpanded variable. Now: a plain literal assignment directly before `bash`, `sh` or `dash` resolves inside that command, and a path outside the worktree is still refused.
